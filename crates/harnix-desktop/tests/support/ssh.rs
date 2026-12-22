use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn unique_test_dir(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() % 1_000_000_000)
        .unwrap_or(0);
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    base.join(format!(
        "hx-m3e2e-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ))
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct PidKillGuard(pub u32);
impl Drop for PidKillGuard {
    fn drop(&mut self) {
        if self.0 > 0 {
            let _ = Command::new("kill")
                .args(["-TERM", &self.0.to_string()])
                .status();
        }
    }
}

fn find_local_harnixd_bin() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("HARNIX_TEST_REMOTE_BIN") {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)?;
    for rel in ["target/debug/harnixd", "target/release/harnixd"] {
        let cand = root.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub struct LocalSshdFixture {
    pub dir: PathBuf,
    _cleanup: DirCleanup,
    child: Child,
    pub ssh_config: PathBuf,
    pub bad_ssh_config: PathBuf,
    pub host_alias: String,
    pub jump_alias: String,
    pub remote_harnixd: PathBuf,
}

impl LocalSshdFixture {
    pub fn start() -> Option<Self> {
        let remote_harnixd = find_local_harnixd_bin()?;
        if !Path::new("/usr/sbin/sshd").is_file() {
            return None;
        }
        let dir = unique_test_dir("sshd");
        fs::create_dir_all(&dir).ok()?;
        let cleanup = DirCleanup(dir.clone());

        let host_key = dir.join("host_ed25519");
        let bad_host_key = dir.join("bad_host_ed25519");
        let user_key = dir.join("user_ed25519");
        for k in [&host_key, &bad_host_key, &user_key] {
            let ok = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(k)
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                return None;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(&user_key, fs::Permissions::from_mode(0o600));
        }

        let user_pub = fs::read_to_string(dir.join("user_ed25519.pub")).ok()?;
        let auth_keys = dir.join("authorized_keys");
        fs::write(&auth_keys, user_pub).ok()?;

        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .ok()?
            .local_addr()
            .ok()?
            .port();

        let host_pub = fs::read_to_string(dir.join("host_ed25519.pub")).ok()?;
        let host_pub_trim = host_pub
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let bad_pub = fs::read_to_string(dir.join("bad_host_ed25519.pub")).ok()?;
        let bad_pub_trim = bad_pub
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");

        let known_hosts = dir.join("known_hosts");
        fs::write(
            &known_hosts,
            format!("[127.0.0.1]:{port} {host_pub_trim}\n"),
        )
        .ok()?;
        let bad_known_hosts = dir.join("bad_known_hosts");
        fs::write(
            &bad_known_hosts,
            format!("[127.0.0.1]:{port} {bad_pub_trim}\n"),
        )
        .ok()?;

        let pid_file = dir.join("sshd.pid");
        let sshd_cfg = dir.join("sshd_config");
        fs::write(
            &sshd_cfg,
            format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {}\n\
                 PidFile {}\n\
                 AuthorizedKeysFile {}\n\
                 PasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\n\
                 PubkeyAuthentication yes\n\
                 StrictModes no\n\
                 UsePAM no\n\
                 AllowTcpForwarding yes\n\
                 AllowStreamLocalForwarding yes\n\
                 StreamLocalBindUnlink yes\n\
                 Subsystem sftp internal-sftp\n\
                 LogLevel ERROR\n",
                host_key.display(),
                pid_file.display(),
                auth_keys.display()
            ),
        )
        .ok()?;

        let user_name = std::env::var("USER").unwrap_or_else(|_| "xdo".to_string());
        let ssh_config = dir.join("ssh_config");
        fs::write(
            &ssh_config,
            format!(
                "Host hx-target\n\
                   HostName 127.0.0.1\n\
                   Port {port}\n\
                   User {user_name}\n\
                   IdentityFile {}\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {}\n\
                   GlobalKnownHostsFile /dev/null\n\
                   NoHostAuthenticationForLocalhost no\n\
                   StrictHostKeyChecking yes\n\
                   ControlMaster no\n\
                   ControlPath none\n\
                 \n\
                 Host hx-hop\n\
                   HostName 127.0.0.1\n\
                   Port {port}\n\
                   User {user_name}\n\
                   IdentityFile {}\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {}\n\
                   GlobalKnownHostsFile /dev/null\n\
                   NoHostAuthenticationForLocalhost no\n\
                   StrictHostKeyChecking yes\n\
                   ProxyJump hx-target\n\
                   ControlMaster no\n\
                   ControlPath none\n",
                user_key.display(),
                known_hosts.display(),
                user_key.display(),
                known_hosts.display(),
            ),
        )
        .ok()?;

        let bad_ssh_config = dir.join("bad_ssh_config");
        fs::write(
            &bad_ssh_config,
            format!(
                "Host hx-target\n\
                   HostName 127.0.0.1\n\
                   Port {port}\n\
                   User {user_name}\n\
                   IdentityFile {}\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {}\n\
                   GlobalKnownHostsFile /dev/null\n\
                   NoHostAuthenticationForLocalhost no\n\
                   StrictHostKeyChecking yes\n",
                user_key.display(),
                bad_known_hosts.display(),
            ),
        )
        .ok()?;

        let mut child = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(&sshd_cfg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Some(Self {
                    dir,
                    _cleanup: cleanup,
                    child,
                    ssh_config,
                    bad_ssh_config,
                    host_alias: "hx-target".to_string(),
                    jump_alias: "hx-hop".to_string(),
                    remote_harnixd,
                });
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }
}

impl Drop for LocalSshdFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
