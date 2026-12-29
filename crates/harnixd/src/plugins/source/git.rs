//! 只读取裸仓库的对象，禁止从仓库加载配置或启动钩子。
use super::{Budget, LockSource, MAX_BYTES, PluginError, invalid, storage};
use std::{
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;
pub fn parse_remote(url: &str, reference: &str) -> Result<(String, String), PluginError> {
    let (base, r) = match url.split_once('#') {
        Some((base, r)) if reference.is_empty() => (base, r),
        Some(_) => return Err(invalid()),
        None => (url, reference),
    };
    let r = if r.is_empty() { "HEAD" } else { r };
    if r.starts_with('-')
        || r.contains("..")
        || r.len() > 255
        || !r
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
    {
        return Err(invalid());
    }
    let url = if let Some(repo) = base.strip_prefix("github:") {
        if repo.split('/').count() != 2
            || repo.split('/').any(|p| {
                p.is_empty()
                    || p.starts_with('.')
                    || !p
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
        {
            return Err(invalid());
        }
        format!("https://github.com/{repo}.git")
    } else {
        base.into()
    };
    let u = url::Url::parse(&url).map_err(|_| invalid())?;
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.host().is_none()
    {
        return Err(invalid());
    }
    Ok((u.to_string(), r.into()))
}
type TreeObjects = std::collections::BTreeMap<String, String>;
struct Repo {
    dir: TempDir,
    deadline: Instant,
}
fn disk_usage(path: &Path) -> Result<u64, PluginError> {
    let mut size = 0;
    let entries = match fs::read_dir(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        r => r.map_err(storage)?,
    };
    for e in entries {
        let e = e.map_err(storage)?;
        // Git 会在扫描期间把临时文件原子改名。结束后再核对一次完整目录。
        let m = match e.metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            r => r.map_err(storage)?,
        };
        size += if m.is_dir() {
            disk_usage(&e.path())?
        } else {
            m.len()
        };
        if size > MAX_BYTES {
            break;
        }
    }
    Ok(size)
}
impl Repo {
    fn run(&self, args: &[&str], limit: u64) -> Result<Vec<u8>, PluginError> {
        let dir = self.dir.path();
        let mut command = Command::new("git");
        let mut child = command
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", dir.join("empty-config"))
            .env("HOME", dir)
            .env(
                "GIT_ALLOW_PROTOCOL",
                if cfg!(test) { "https:file" } else { "https" },
            )
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args([
                "-c",
                "core.hooksPath=disabled-hooks",
                "-c",
                "http.followRedirects=false",
                "-c",
                "credential.helper=",
                "-c",
                "protocol.ext.allow=never",
                "-c",
                "fetch.fsckObjects=true",
                "-c",
                "gc.auto=0",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(storage)?;
        let out = child.stdout.take().ok_or_else(invalid)?;
        let reader = std::thread::spawn(move || {
            let mut data = Vec::new();
            out.take(limit + 1).read_to_end(&mut data)?;
            Ok::<_, std::io::Error>(data)
        });
        let mut interrupted = None;
        let result = loop {
            if Instant::now() >= self.deadline
                || args[0] == "fetch"
                    && disk_usage(dir).unwrap_or_else(|e| {
                        interrupted = Some(e);
                        u64::MAX
                    }) > MAX_BYTES
            {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            if let Some(status) = child.try_wait().map_err(storage)? {
                break status.success();
            }
            std::thread::sleep(Duration::from_millis(4));
        };
        if let Some(e) = interrupted {
            return Err(e);
        }
        let bytes = reader.join().map_err(|_| invalid())?.map_err(storage)?;
        if !result
            || bytes.len() as u64 > limit
            || args[0] == "fetch" && disk_usage(dir)? > MAX_BYTES
        {
            return Err(PluginError::new(
                "GIT_READ_FAILED",
                format!("无法在限制内执行 git {}", args[0]),
            ));
        }
        Ok(bytes)
    }
    fn fetch(url: &str, r: &str) -> Result<(Self, String), PluginError> {
        let repo = Self {
            dir: tempfile::tempdir().map_err(storage)?,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        repo.run(&["init", "--bare", "--template=", "."], 4096)?;
        repo.run(
            &[
                "fetch",
                "--depth=1",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
                url,
                r,
            ],
            4096,
        )?;
        let commit =
            String::from_utf8(repo.run(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"], 128)?)
                .map_err(|_| invalid())?
                .trim()
                .to_owned();
        Ok((repo, commit))
    }
    fn export(
        &self,
        commit: &str,
        dest: &Path,
        exec_paths: &mut std::collections::BTreeSet<String>,
    ) -> Result<TreeObjects, PluginError> {
        let mut objects = TreeObjects::new();
        let tree = self.run(&["rev-parse", &format!("{commit}^{{tree}}")], 128)?;
        objects.insert(
            String::new(),
            String::from_utf8(tree)
                .map_err(|_| invalid())?
                .trim()
                .to_string(),
        );
        let data = self.run(&["ls-tree", "-r", "-t", "-l", "-z", commit], MAX_BYTES)?;
        let mut budget = Budget::default();
        for line in std::str::from_utf8(&data)
            .map_err(|_| invalid())?
            .split_terminator('\0')
        {
            let (heading, path) = line.split_once('\t').ok_or_else(invalid)?;
            let mut cols = heading.split_whitespace();
            objects.insert(
                path.to_string(),
                heading
                    .split_whitespace()
                    .nth(2)
                    .ok_or_else(invalid)?
                    .into(),
            );
            let mode = cols.next().ok_or_else(invalid)?;
            if mode == "040000" {
                budget.add(path, 0)?;
                continue;
            }
            if !matches!(mode, "100644" | "100755") || cols.next() != Some("blob") {
                return Err(invalid());
            }
            let hash = cols.next().ok_or_else(invalid)?;
            let size = cols
                .next()
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?;
            budget.add(path, size)?;
            let data = self.run(&["cat-file", "blob", hash], size)?;
            if mode == "100755" {
                exec_paths.insert(path.to_string());
            }
            super::write_blob(&dest.join(path), mode == "100755", size, &mut &data[..])?;
        }
        Ok(objects)
    }
}
pub fn resolve_git(url: &str, reference: &str) -> Result<String, PluginError> {
    let (url, r) = parse_remote(url, reference)?;
    Ok(Repo::fetch(&url, &r)?.1)
}
pub(super) fn snapshot(
    url: &str,
    reference: &str,
    dest: &Path,
    exec_paths: &mut std::collections::BTreeSet<String>,
) -> Result<(LockSource, TreeObjects), PluginError> {
    let (url, r) = parse_remote(url, reference)?;
    let (repo, commit) = Repo::fetch(&url, &r)?;
    let objects = repo.export(&commit, dest, exec_paths)?;
    Ok((
        LockSource {
            kind: "git".into(),
            url: Some(url),
            git_ref: Some(r),
            commit: Some(commit),
            path: None,
        },
        objects,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn git_ref_is_pinned() {
        let src = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(src.path())
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", src.path().join("none"))
                    .args([
                        "-c",
                        "user.email=test@example.org",
                        "-c",
                        "user.name=test",
                        "-c",
                        "core.hooksPath=no-hooks"
                    ])
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        git(&["init", "--template=", "-b", "main"]);
        let file = src.path().join("review.md");
        fs::write(&file, b"one").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "one"]);
        git(&["tag", "v1"]);
        let (cache, commit) = Repo::fetch(src.path().to_str().unwrap(), "main").unwrap();
        fs::write(&file, b"two").unwrap();
        git(&["commit", "-am", "two"]);
        let dest = tempfile::tempdir().unwrap();
        cache
            .export(&commit, dest.path(), &mut std::collections::BTreeSet::new())
            .unwrap();
        assert_eq!(fs::read(dest.path().join("review.md")).unwrap(), b"one");
        assert_eq!(
            Repo::fetch(src.path().to_str().unwrap(), "v1").unwrap().1,
            commit
        );
        assert_ne!(
            Repo::fetch(src.path().to_str().unwrap(), "main").unwrap().1,
            commit
        );
    }
}
