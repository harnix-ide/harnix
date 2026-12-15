//! 只读 HTTP 包缓存代理（ADR 0002 转正：GET/HEAD 白名单 + 拒绝 CONNECT 与 `github.com`）。

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::Notify;

use crate::crypto::sha256_hex;

/// 默认放行的包仓库只读域名白名单（拒绝 `github.com`、原始直连与任意站点）。
pub const ALLOWED_PACKAGE_DOMAINS: &[&str] = &[
    "index.crates.io",
    "static.crates.io",
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "proxy.golang.org",
];

/// 判断目标主机名（可带 `:port`）是否处于包仓库白名单内。
pub fn is_domain_allowed(authority: &str) -> bool {
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    ALLOWED_PACKAGE_DOMAINS
        .iter()
        .any(|allowed| *allowed == host)
}

#[derive(Debug, Default)]
pub struct ProxyStats {
    pub total_requests: AtomicU64,
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    pub upstream_fetches: AtomicU64,
    pub blocked_requests: AtomicU64,
}

#[derive(Debug, Clone)]
pub struct ProxyStatsSnapshot {
    pub total_requests: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub upstream_fetches: u64,
    pub blocked_requests: u64,
}

struct ProxyContext {
    cache_dir: PathBuf,
    upstream_proxy: Option<String>,
    offline_only: AtomicBool,
    stats: ProxyStats,
    shutdown: Notify,
}

pub struct PackageCacheProxy {
    ctx: Arc<ProxyContext>,
    tcp_addr: SocketAddr,
    #[cfg(unix)]
    uds_path: Option<PathBuf>,
}

impl PackageCacheProxy {
    /// 启动本机只读包缓存代理（绑定 loopback TCP；Unix 上可选同步绑定 UDS 供 `bwrap` 使用）。
    pub async fn start(
        cache_dir: PathBuf,
        upstream_proxy: Option<String>,
        uds_path: Option<PathBuf>,
    ) -> io::Result<Self> {
        fs::create_dir_all(cache_dir.join("blobs"))?;
        let ctx = Arc::new(ProxyContext {
            cache_dir,
            upstream_proxy,
            offline_only: AtomicBool::new(false),
            stats: ProxyStats::default(),
            shutdown: Notify::new(),
        });

        let tcp_listener = TcpListener::bind("127.0.0.1:0").await?;
        let tcp_addr = tcp_listener.local_addr()?;

        let ctx_tcp = Arc::clone(&ctx);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = tcp_listener.accept() => {
                        match res {
                            Ok((stream, _)) => {
                                let c = Arc::clone(&ctx_tcp);
                                tokio::spawn(async move {
                                    let _ = handle_client(stream, c).await;
                                });
                            }
                            Err(_) => break,
                        }
                    }
                    _ = ctx_tcp.shutdown.notified() => break,
                }
            }
        });

        #[cfg(unix)]
        let bound_uds = if let Some(path) = uds_path {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            if path.exists() {
                let _ = fs::remove_file(&path);
            }
            let uds_listener = UnixListener::bind(&path)?;
            let ctx_uds = Arc::clone(&ctx);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        res = uds_listener.accept() => {
                            match res {
                                Ok((stream, _)) => {
                                    let c = Arc::clone(&ctx_uds);
                                    tokio::spawn(async move {
                                        let _ = handle_client(stream, c).await;
                                    });
                                }
                                Err(_) => break,
                            }
                        }
                        _ = ctx_uds.shutdown.notified() => break,
                    }
                }
            });
            Some(path)
        } else {
            None
        };

        #[cfg(not(unix))]
        let _ = uds_path;

        Ok(Self {
            ctx,
            tcp_addr,
            #[cfg(unix)]
            uds_path: bound_uds,
        })
    }

    pub fn tcp_port(&self) -> u16 {
        self.tcp_addr.port()
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.tcp_addr.port())
    }

    pub fn uds_path(&self) -> Option<&Path> {
        #[cfg(unix)]
        {
            self.uds_path.as_deref()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// 切换离线模式（命中本地缓存直接返回，未命中直接拒绝而不连外网）。
    pub fn set_offline_only(&self, offline: bool) {
        self.ctx.offline_only.store(offline, Ordering::SeqCst);
    }

    /// 预写入给定 URL 的缓存体（便于离线测试验证缓存命中与本地路由）。
    pub fn seed_cache_entry(&self, upstream_url: &str, bytes: &[u8]) -> io::Result<()> {
        let key = sha256_hex(upstream_url.as_bytes());
        let blob_path = self.ctx.cache_dir.join("blobs").join(key);
        fs::write(blob_path, bytes)
    }

    pub fn stats_snapshot(&self) -> ProxyStatsSnapshot {
        ProxyStatsSnapshot {
            total_requests: self.ctx.stats.total_requests.load(Ordering::SeqCst),
            cache_hits: self.ctx.stats.cache_hits.load(Ordering::SeqCst),
            cache_misses: self.ctx.stats.cache_misses.load(Ordering::SeqCst),
            upstream_fetches: self.ctx.stats.upstream_fetches.load(Ordering::SeqCst),
            blocked_requests: self.ctx.stats.blocked_requests.load(Ordering::SeqCst),
        }
    }

    pub fn shutdown(&self) {
        self.ctx.shutdown.notify_waiters();
        #[cfg(unix)]
        if let Some(p) = &self.uds_path {
            let _ = fs::remove_file(p);
        }
    }
}

impl Drop for PackageCacheProxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_client<S>(stream: S, ctx: Arc<ProxyContext>) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(stream);
    loop {
        let mut request_line = String::new();
        let n = reader.read_line(&mut request_line).await?;
        if n == 0 {
            break;
        }
        let trimmed_line = request_line.trim_end_matches(['\r', '\n']);
        if trimmed_line.is_empty() {
            continue;
        }

        ctx.stats.total_requests.fetch_add(1, Ordering::SeqCst);

        let parts: Vec<&str> = trimmed_line.split_whitespace().collect();
        if parts.len() < 2 {
            write_simple_resp(reader.get_mut(), 400, "Bad Request", b"bad request line").await?;
            break;
        }
        let method = parts[0];
        let target = parts[1];

        let mut host_header: Option<String> = None;
        let mut content_length = 0usize;
        let mut close_after = parts
            .get(2)
            .is_some_and(|v| v.eq_ignore_ascii_case("HTTP/1.0"));
        loop {
            let mut hline = String::new();
            let hn = reader.read_line(&mut hline).await?;
            if hn == 0 {
                break;
            }
            let htrimmed = hline.trim_end_matches(['\r', '\n']);
            if htrimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = htrimmed.split_once(':') {
                if k.trim().eq_ignore_ascii_case("host") {
                    host_header = Some(v.trim().to_string());
                } else if k.trim().eq_ignore_ascii_case("content-length") {
                    content_length = v.trim().parse().unwrap_or(0);
                } else if k.trim().eq_ignore_ascii_case("connection") {
                    if v.trim().eq_ignore_ascii_case("close") {
                        close_after = true;
                    } else if v.trim().eq_ignore_ascii_case("keep-alive") {
                        close_after = false;
                    }
                }
            }
        }
        if content_length > 0 {
            let mut discard = vec![0u8; content_length.min(1024 * 1024)];
            let _ = reader.read_exact(&mut discard).await;
        }

        if method.eq_ignore_ascii_case("CONNECT")
            || (!method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD"))
        {
            ctx.stats.blocked_requests.fetch_add(1, Ordering::SeqCst);
            write_simple_resp(
                reader.get_mut(),
                403,
                "Forbidden",
                b"CONNECT and write methods are blocked by Harnix read-only proxy",
            )
            .await?;
            break;
        }

        let upstream_url = if let Some(rest) = target.strip_prefix("http://") {
            let authority = rest.split('/').next().unwrap_or("");
            if !is_domain_allowed(authority) {
                ctx.stats.blocked_requests.fetch_add(1, Ordering::SeqCst);
                write_simple_resp(
                    reader.get_mut(),
                    403,
                    "Forbidden",
                    format!("domain blocked by allowlist: {authority}").as_bytes(),
                )
                .await?;
                if close_after {
                    break;
                }
                continue;
            }
            format!("https://{rest}")
        } else if let Some(idx_path) = target.strip_prefix("/index/") {
            if !is_safe_url_subpath(idx_path) {
                ctx.stats.blocked_requests.fetch_add(1, Ordering::SeqCst);
                write_simple_resp(reader.get_mut(), 403, "Forbidden", b"unsafe index path").await?;
                if close_after {
                    break;
                }
                continue;
            }
            format!("https://index.crates.io/{idx_path}")
        } else if let Some(crate_path) = target.strip_prefix("/crates/") {
            if !is_safe_url_subpath(crate_path) {
                ctx.stats.blocked_requests.fetch_add(1, Ordering::SeqCst);
                write_simple_resp(reader.get_mut(), 403, "Forbidden", b"unsafe crate path").await?;
                if close_after {
                    break;
                }
                continue;
            }
            format!("https://static.crates.io/crates/{crate_path}")
        } else {
            ctx.stats.blocked_requests.fetch_add(1, Ordering::SeqCst);
            write_simple_resp(
                reader.get_mut(),
                403,
                "Forbidden",
                b"target not in Harnix package cache routes",
            )
            .await?;
            if close_after {
                break;
            }
            continue;
        };

        let mut body = match fetch_cached_or_upstream(&ctx, &upstream_url).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                write_simple_resp(reader.get_mut(), 404, "Not Found", b"not found").await?;
                if close_after {
                    break;
                }
                continue;
            }
            Err(err) => {
                write_simple_resp(
                    reader.get_mut(),
                    502,
                    "Bad Gateway",
                    err.to_string().as_bytes(),
                )
                .await?;
                if close_after {
                    break;
                }
                continue;
            }
        };

        if upstream_url == "https://index.crates.io/config.json"
            && let Some(ref host) = host_header
            && let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(&body)
            && let Some(obj) = json.as_object_mut()
        {
            obj.insert(
                "dl".to_string(),
                serde_json::Value::String(format!(
                    "http://{host}/crates/{{crate}}/{{crate}}-{{version}}.crate"
                )),
            );
            if let Ok(rewritten) = serde_json::to_vec(&json) {
                body = rewritten;
            }
        }

        let conn_hdr = if close_after { "close" } else { "keep-alive" };
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: {conn_hdr}\r\n\r\n",
            body.len()
        );
        let writer = reader.get_mut();
        writer.write_all(header.as_bytes()).await?;
        if !method.eq_ignore_ascii_case("HEAD") {
            writer.write_all(&body).await?;
        }
        writer.flush().await?;
        if close_after {
            break;
        }
    }
    Ok(())
}

async fn fetch_cached_or_upstream(ctx: &ProxyContext, url: &str) -> io::Result<Option<Vec<u8>>> {
    let key = sha256_hex(url.as_bytes());
    let blob_path = ctx.cache_dir.join("blobs").join(&key);
    let miss_marker = ctx.cache_dir.join("blobs").join(format!("{key}.404"));

    if blob_path.is_file() {
        ctx.stats.cache_hits.fetch_add(1, Ordering::SeqCst);
        return Ok(Some(fs::read(&blob_path)?));
    }
    if miss_marker.is_file() {
        ctx.stats.cache_hits.fetch_add(1, Ordering::SeqCst);
        return Ok(None);
    }

    ctx.stats.cache_misses.fetch_add(1, Ordering::SeqCst);
    if ctx.offline_only.load(Ordering::SeqCst) {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            format!("offline cache miss for {url}"),
        ));
    }

    ctx.stats.upstream_fetches.fetch_add(1, Ordering::SeqCst);
    let tmp_out = ctx
        .cache_dir
        .join("blobs")
        .join(format!("{key}.{}.tmp", std::process::id()));

    let mut cmd = tokio::process::Command::new("curl");
    cmd.args(["-sS", "-L", "--max-time", "30", "-w", "%{http_code}", "-o"])
        .arg(&tmp_out)
        .arg(url);

    if let Some(ref p) = ctx.upstream_proxy {
        cmd.env("HTTP_PROXY", p).env("HTTPS_PROXY", p);
    }

    let out = cmd.output().await?;
    if !out.status.success() {
        let _ = fs::remove_file(&tmp_out);
        return Err(io::Error::other(format!(
            "curl failed for {url}: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }

    let code_str = String::from_utf8_lossy(&out.stdout);
    let status_code: u16 = code_str.trim().parse().unwrap_or(0);
    if status_code == 404 {
        let _ = fs::remove_file(&tmp_out);
        fs::write(&miss_marker, b"404")?;
        return Ok(None);
    }
    if !(200..300).contains(&status_code) {
        let _ = fs::remove_file(&tmp_out);
        return Err(io::Error::other(format!(
            "upstream returned HTTP {status_code} for {url}"
        )));
    }

    fs::rename(&tmp_out, &blob_path)?;
    Ok(Some(fs::read(&blob_path)?))
}

fn is_safe_url_subpath(subpath: &str) -> bool {
    !subpath.is_empty()
        && !subpath.contains("..")
        && !subpath.contains('?')
        && !subpath.contains('#')
        && !subpath.contains('\\')
        && subpath
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
}

async fn write_simple_resp<W>(
    writer: &mut W,
    status: u16,
    reason: &str,
    body: &[u8],
) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n",
        body.len()
    );
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await
}
