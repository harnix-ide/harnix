//! 基于 Codex `domain_matcher` 策略思路的只读 HTTP 包归档缓存代理原型（D66）。
//!
//! 特性：
//! - 严格域名白名单：只代理 `index.crates.io` 与 `static.crates.io`，拒绝 `github.com` 及任意 CONNECT 隧道；
//! - 动态重写稀疏索引 `config.json` 的 `"dl"` 地址，使冷/热缓存的 `.crate` 下载统一经本代理落盘缓存；
//! - 缓存索引由宿主机按 URL + SHA-256 独立保存，完全取消对宿主 `~/.cargo` 的可写共享。

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[cfg(unix)]
use tokio::net::UnixListener;

const ALLOWED_DOMAINS: &[&str] = &["index.crates.io", "static.crates.io"];

/// 代理运行统计，用于断言冷构建抓包数、热构建零回源以及越界域名阻断数。
#[derive(Debug, Default)]
pub struct ProxyStats {
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    pub upstream_fetches: AtomicU64,
    pub blocked_requests: AtomicU64,
}

#[derive(Debug, Clone, Copy)]
pub struct ProxyCounters {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub upstream_fetches: u64,
    pub blocked_requests: u64,
}

impl ProxyStats {
    pub fn snapshot(&self) -> ProxyCounters {
        ProxyCounters {
            cache_hits: self.cache_hits.load(Ordering::SeqCst),
            cache_misses: self.cache_misses.load(Ordering::SeqCst),
            upstream_fetches: self.upstream_fetches.load(Ordering::SeqCst),
            blocked_requests: self.blocked_requests.load(Ordering::SeqCst),
        }
    }
}

pub struct ReadOnlyCacheProxy {
    pub listen_addr: SocketAddr,
    pub uds_path: Option<PathBuf>,
    pub stats: Arc<ProxyStats>,
    pub offline_only: Arc<AtomicBool>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl ReadOnlyCacheProxy {
    /// 启动本地只读 HTTP 缓存代理；在 Unix 平台可选同步监听 UDS 供 Linux `--unshare-net` 桥接。
    pub async fn start(
        cache_dir: PathBuf,
        uds_path: Option<PathBuf>,
        upstream_proxy: Option<String>,
    ) -> io::Result<Self> {
        fs::create_dir_all(cache_dir.join("blobs"))?;

        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let listen_addr = tcp.local_addr()?;

        #[cfg(unix)]
        let unix_listener = if let Some(ref p) = uds_path {
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent)?;
            }
            if p.exists() {
                let _ = fs::remove_file(p);
            }
            let ul = UnixListener::bind(p)?;
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
            Some(ul)
        } else {
            None
        };

        let stats = Arc::new(ProxyStats::default());
        let offline_only = Arc::new(AtomicBool::new(false));
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

        let ctx = Arc::new(ProxyContext {
            cache_dir,
            upstream_proxy,
            stats: Arc::clone(&stats),
            offline_only: Arc::clone(&offline_only),
        });

        tokio::spawn(async move {
            loop {
                #[cfg(unix)]
                let unix_accept = async {
                    if let Some(ref ul) = unix_listener {
                        ul.accept().await
                    } else {
                        std::future::pending().await
                    }
                };

                #[cfg(not(unix))]
                let unix_accept = std::future::pending::<io::Result<(tokio::net::TcpStream, ())>>();

                tokio::select! {
                    accepted = tcp.accept() => {
                        if let Ok((stream, _)) = accepted {
                            let c = Arc::clone(&ctx);
                            tokio::spawn(async move {
                                let _ = handle_http_conn(stream, c).await;
                            });
                        }
                    }
                    accepted = unix_accept => {
                        if let Ok((stream, _)) = accepted {
                            let c = Arc::clone(&ctx);
                            tokio::spawn(async move {
                                let _ = handle_http_conn(stream, c).await;
                            });
                        }
                    }
                    _ = &mut shutdown_rx => break,
                }
            }
        });

        Ok(Self {
            listen_addr,
            uds_path,
            stats,
            offline_only,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn set_offline_only(&self, offline: bool) {
        self.offline_only.store(offline, Ordering::SeqCst);
    }
}

impl Drop for ReadOnlyCacheProxy {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(ref p) = self.uds_path {
            let _ = fs::remove_file(p);
        }
    }
}

struct ProxyContext {
    cache_dir: PathBuf,
    upstream_proxy: Option<String>,
    stats: Arc<ProxyStats>,
    offline_only: Arc<AtomicBool>,
}

/// 严格校验域名是否命中只读包缓存白名单（拒绝任意 `github.com` 放行，对齐 D66）。
pub fn is_domain_allowed(host: &str) -> bool {
    let bare = host.split(':').next().unwrap_or(host).trim();
    ALLOWED_DOMAINS
        .iter()
        .any(|allowed| bare.eq_ignore_ascii_case(allowed))
}

async fn handle_http_conn<S>(stream: S, ctx: Arc<ProxyContext>) -> io::Result<()>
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

        let parts: Vec<&str> = trimmed_line.split_whitespace().collect();
        if parts.len() < 2 {
            write_simple_resp(reader.get_mut(), 400, "Bad Request", b"bad request line").await?;
            break;
        }
        let method = parts[0];
        let target = parts[1];

        let mut host_header: Option<String> = None;
        let mut content_length = 0usize;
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
                }
            }
        }
        if content_length > 0 {
            let mut discard = vec![0u8; content_length.min(1024 * 1024)];
            let _ = reader.read_exact(&mut discard).await;
        }

        // 拒绝 HTTP CONNECT 与任何非 GET/HEAD 写方法。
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

        // 允许两种访问形式：
        // 1. 显式绝对代理 URL（http://index.crates.io/... / http://github.com/...）
        // 2. Cargo sparse index 本机路由（/index/... 与 /crates/...）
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
                continue;
            }
            format!("https://{rest}")
        } else if let Some(idx_path) = target.strip_prefix("/index/") {
            if !is_safe_url_subpath(idx_path) {
                ctx.stats.blocked_requests.fetch_add(1, Ordering::SeqCst);
                write_simple_resp(reader.get_mut(), 403, "Forbidden", b"unsafe index path").await?;
                continue;
            }
            format!("https://index.crates.io/{idx_path}")
        } else if let Some(crate_path) = target.strip_prefix("/crates/") {
            if !is_safe_url_subpath(crate_path) {
                ctx.stats.blocked_requests.fetch_add(1, Ordering::SeqCst);
                write_simple_resp(reader.get_mut(), 403, "Forbidden", b"unsafe crate path").await?;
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
            continue;
        };

        let mut body = match fetch_cached_or_upstream(&ctx, &upstream_url).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                write_simple_resp(reader.get_mut(), 404, "Not Found", b"not found").await?;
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
                continue;
            }
        };

        // 若请求的是稀疏索引 config.json，把 dl 地址动态指向当前代理的 Host，避免改写磁盘原始缓存。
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

        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: keep-alive\r\n\r\n",
            body.len()
        );
        let writer = reader.get_mut();
        writer.write_all(header.as_bytes()).await?;
        if !method.eq_ignore_ascii_case("HEAD") {
            writer.write_all(&body).await?;
        }
        writer.flush().await?;
    }
    Ok(())
}

async fn fetch_cached_or_upstream(ctx: &ProxyContext, url: &str) -> io::Result<Option<Vec<u8>>> {
    let key = url_cache_key(url);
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

fn url_cache_key(url: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(url.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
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
