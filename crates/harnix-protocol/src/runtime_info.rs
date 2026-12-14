//! 运行时目录定位、`0700` 目录权限设置与 `harnix.json` 原子读写。

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const RUNTIME_INFO_FILENAME: &str = "harnix.json";
pub const TOKEN_FILENAME: &str = "harnix.token";
pub const SOCKET_FILENAME: &str = "harnixd.sock";
pub const LOCK_FILENAME: &str = "harnixd.lock";

/// 服务端监听端点的传输类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointKind {
    UnixSocket,
    TcpLoopback,
}

/// 写入运行信息文件 `harnix.json` 的服务端连接元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub version: String,
    pub protocol_version: u32,
    pub pid: u32,
    pub endpoint: String,
    pub endpoint_kind: EndpointKind,
    pub token_file: String,
    pub started_at_ms: u64,
}

/// 按设计规格返回当前平台默认的运行信息目录。
pub fn default_runtime_dir() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = env::var_os("HOME").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "HOME is not set; cannot locate runtime dir",
            )
        })?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Harnix")
            .join("runtime"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = env::var_os("XDG_RUNTIME_DIR")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("harnix"));
        }
        let home = env::var_os("HOME").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "neither XDG_RUNTIME_DIR nor HOME is set",
            )
        })?;
        Ok(PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("harnix"))
    }
    #[cfg(target_os = "windows")]
    {
        let base = env::var_os("LOCALAPPDATA")
            .or_else(|| env::var_os("USERPROFILE"))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "LOCALAPPDATA is not set; cannot locate runtime dir",
                )
            })?;
        Ok(PathBuf::from(base).join("Harnix").join("runtime"))
    }
}

/// 确保运行时目录存在，并在 Unix 平台将其权限收紧为 `0700`。
pub fn ensure_secure_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// 先写临时文件再原子重命名，避免客户端读到半截 `harnix.json`。
pub fn write_runtime_info_atomic(path: &Path, info: &RuntimeInfo) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_secure_dir(parent)?;
    }
    let tmp_path = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(info)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    fs::write(&tmp_path, json)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// 从磁盘读取并解析 `harnix.json`。
pub fn read_runtime_info(path: &Path) -> io::Result<RuntimeInfo> {
    let raw = fs::read(path)?;
    serde_json::from_slice(&raw).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}
