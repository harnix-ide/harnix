use super::CargoProject;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Verification {
    pending: HashSet<PathBuf>,
    #[serde(skip)]
    root: Option<PathBuf>,
    // 后台进程编号只在当前运行时有效，不能带到重启后的任务。
    #[serde(skip)]
    background: HashMap<String, Check>,
    failures: Vec<Check>,
    last_success: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Check {
    cwd: PathBuf,
    kind: Kind,
    argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Kind {
    Test,
    Build,
    Lint,
}

impl Verification {
    pub(super) fn bind_workspace(&mut self, root: &Path) {
        self.root = Some(root.to_owned());
    }

    pub(super) fn pending_files(&self) -> Vec<String> {
        let mut files: Vec<_> = self
            .pending
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        files.sort();
        files
    }

    pub(super) fn guidance(&self) -> String {
        let files = self.pending_files();
        if files.is_empty() {
            return String::new();
        }
        let project = self
            .root
            .as_deref()
            .map(CargoProject::load)
            .unwrap_or_default();
        let mut affected = std::collections::BTreeSet::new();
        let mut direct = std::collections::BTreeSet::new();
        for file in &files {
            if let Some(pkg) = project.owner(Path::new(file)) {
                direct.insert(pkg.name.clone());
                affected.extend(project.dependents(&pkg.name));
            }
        }
        let mut text = format!(
            "仍待检查的文件（共 {} 个）：{}",
            files.len(),
            files
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
        if !direct.is_empty() {
            let packages = direct
                .iter()
                .map(|n| format!(" -p {n}"))
                .collect::<String>();
            text.push_str(&format!("\n建议运行 cargo test --offline{packages}"));
            let downstream = affected
                .difference(&direct)
                .take(12)
                .cloned()
                .collect::<Vec<_>>();
            if !downstream.is_empty() {
                text.push_str(&format!("\n可能受影响的下游包：{}", downstream.join(", ")));
            }
        }
        text
    }

    pub(super) fn written(&mut self, paths: &[String]) {
        // 按工具调用顺序记录，同一批里先检查再写也要重验。
        for path in paths {
            if !path.ends_with(".md") && !path.ends_with(".txt") {
                self.pending.insert(relative_path(path));
                self.last_success = None;
                self.background.clear();
            }
        }
    }

    pub(super) fn command(&mut self, args: &Value, ok: bool) {
        let Some(check) = Check::parse(args) else {
            return;
        };
        self.record(check, ok);
    }

    pub(super) fn start_background(&mut self, id: &str, args: &Value) {
        if let Some(check) = Check::parse(args) {
            self.background.insert(id.to_owned(), check);
        }
    }

    pub(super) fn finish_background(&mut self, id: &str, code: i32) {
        if let Some(check) = self.background.remove(id) {
            self.record(check, code == 0);
        }
    }

    fn record(&mut self, check: Check, ok: bool) {
        // 只重置同目录、同参数的结果，避免另一组测试通过后掩盖失败。
        self.failures.retain(|failed| failed != &check);
        if ok {
            let project = if check.is_cargo() && !self.pending.is_empty() {
                self.root
                    .as_deref()
                    .map(CargoProject::load)
                    .unwrap_or_default()
            } else {
                CargoProject::default()
            };
            self.pending.retain(|path| !check.covers(path, &project));
            self.last_success = Some(check.argv.join(" "));
        } else {
            self.failures.push(check);
        }
    }

    pub(super) fn status(&self) -> &'static str {
        if !self.failures.is_empty() {
            "failed"
        } else if !self.pending.is_empty() {
            "unverified"
        } else if self.last_success.is_some() {
            "verified"
        } else {
            "none"
        }
    }

    pub(super) fn last_command(&self) -> Option<String> {
        self.failures
            .last()
            .map(|check| check.argv.join(" "))
            .or_else(|| self.last_success.clone())
    }
}

fn relative_path(path: &str) -> PathBuf {
    PathBuf::from(path.replace('\\', "/"))
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect()
}

impl Check {
    fn is_cargo(&self) -> bool {
        matches!(
            self.argv[0].rsplit(['/', '\\']).next(),
            Some("cargo" | "cargo.exe" | "cargo.cmd")
        )
    }

    fn covers(&self, path: &Path, project: &CargoProject) -> bool {
        let in_dir = path.starts_with(&self.cwd);
        let rust = path.extension().is_some_and(|e| e == "rs")
            || path
                .file_name()
                .is_some_and(|f| f == "Cargo.toml" || f == "Cargo.lock");
        if !self.is_cargo() {
            let program = self.argv[0]
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("")
                .trim_end_matches(".exe")
                .trim_end_matches(".cmd");
            let compatible = match path.extension().and_then(|v| v.to_str()) {
                Some("go" | "mod" | "sum") => program == "go",
                Some("py" | "pyi") => {
                    matches!(program, "python" | "python3" | "py.test" | "pytest")
                }
                Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs") => {
                    matches!(program, "node" | "npm" | "pnpm" | "yarn" | "bun")
                }
                _ => !rust,
            };
            return in_dir && compatible;
        }
        let args: Vec<_> = self
            .argv
            .iter()
            .skip(1)
            .map(String::as_str)
            .take_while(|a| *a != "--")
            .collect();
        if args.contains(&"fmt")
            || matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("js" | "jsx" | "ts" | "tsx" | "py" | "go")
            )
        {
            return false;
        }
        let values = |option: &str| -> Vec<&str> {
            args.iter()
                .enumerate()
                .filter_map(|(i, a)| {
                    if *a == option {
                        return args.get(i + 1).copied();
                    }
                    a.strip_prefix(option)?.strip_prefix('=')
                })
                .collect()
        };
        let mut selected = values("--package");
        selected.extend(values("-p"));
        selected.extend(args.iter().filter_map(|a| {
            a.strip_prefix("-p")
                .filter(|v| !v.is_empty() && !v.starts_with('='))
        }));
        let excluded = values("--exclude");
        let manifests = values("--manifest-path");
        let all = args.contains(&"--workspace") || args.contains(&"--all");
        let Some(pkg) = project.owner(path) else {
            if all && excluded.is_empty() && self.cwd.as_os_str().is_empty() && manifests.is_empty()
            {
                return project.packages.is_empty()
                    || path == Path::new("Cargo.toml")
                    || path == Path::new("Cargo.lock");
            }
            return project.packages.is_empty()
                && in_dir
                && selected.is_empty()
                && excluded.is_empty()
                && manifests.is_empty();
        };
        if excluded
            .iter()
            .any(|n| *n == pkg.name || n.contains(['*', '?', '[']))
        {
            return false;
        }
        let mut dir = self.cwd.clone();
        if let Some(manifest) = manifests.first() {
            let target = dir.join(relative_path(manifest));
            if target.file_name().is_none_or(|f| f != "Cargo.toml")
                || target
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            {
                return false;
            }
            dir = target.parent().unwrap_or(Path::new("")).to_owned();
            if !dir.as_os_str().is_empty()
                && !project
                    .packages
                    .iter()
                    .any(|p| dir == Path::new(&p.rel_dir))
            {
                return false;
            }
        }
        let matches_package = if all {
            true
        } else if !selected.is_empty() {
            selected.contains(&pkg.name.as_str())
        } else if let Some(member) = project.owner(&dir) {
            member.name == pkg.name
        } else {
            project
                .default_members
                .as_ref()
                .is_none_or(|list| list.contains(&pkg.name))
        };
        if !matches_package {
            return false;
        }
        let rel = path.strip_prefix(&pkg.rel_dir).unwrap_or(path);
        if args.contains(&"--all-targets") {
            return true;
        }
        let restricted = args.iter().any(|a| {
            matches!(
                a.split('=').next().unwrap_or(""),
                "--lib"
                    | "--doc"
                    | "--bin"
                    | "--bins"
                    | "--test"
                    | "--tests"
                    | "--example"
                    | "--examples"
                    | "--bench"
                    | "--benches"
            )
        });
        let default_test = !restricted && args.contains(&"test");
        for (folder, flag, group, by_default) in [
            ("tests", "--test", "--tests", default_test),
            ("examples", "--example", "--examples", default_test),
            ("benches", "--bench", "--benches", false),
            ("src/bin", "--bin", "--bins", !restricted),
        ] {
            if let Ok(rest) = rel.strip_prefix(folder) {
                let name = rest
                    .components()
                    .next()
                    .and_then(|c| c.as_os_str().to_str())
                    .unwrap_or("")
                    .trim_end_matches(".rs");
                return by_default || args.contains(&group) || values(flag).contains(&name);
            }
        }
        if rel == Path::new("src/main.rs") && restricted {
            return args.contains(&"--bins") || values("--bin").contains(&pkg.name.as_str());
        }
        true
    }

    fn parse(input: &Value) -> Option<Self> {
        let program = input.get("program")?.as_str()?;
        let args: Vec<_> = input
            .get("args")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(Value::as_str)
            .collect::<Option<_>>()?;
        let name = program.rsplit(['/', '\\']).next()?;
        let name = name
            .strip_suffix(".exe")
            .or_else(|| name.strip_suffix(".cmd"))
            .unwrap_or(name);
        let kind = classify(name, &args)?;
        let cwd = relative_path(
            input
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim(),
        );
        let argv = std::iter::once(program)
            .chain(args)
            .map(str::to_owned)
            .collect();
        Some(Self { cwd, kind, argv })
    }
}

fn classify(program: &str, mut args: &[&str]) -> Option<Kind> {
    use Kind::*;

    if args.iter().any(|arg| {
        let flag = arg.split_once('=').map_or(*arg, |(key, _)| key);
        matches!(
            flag,
            "-h" | "--help"
                | "-V"
                | "--version"
                | "--list"
                | "--dry-run"
                | "--if-present"
                | "--collect-only"
                | "--co"
                | "--fixtures"
        ) || (program == "go" && matches!(flag, "-list" | "-n" | "-help"))
            || (program == "npm" && flag == "-v")
    }) {
        return None;
    }
    if program == "cargo" {
        while let [flag, rest @ ..] = args
            && (flag.starts_with('+')
                || matches!(
                    *flag,
                    "--offline" | "--locked" | "--frozen" | "-q" | "--quiet" | "-v" | "--verbose"
                ))
        {
            args = rest;
        }
    }
    match (program, args) {
        ("cargo", ["test", ..]) if args.contains(&"--no-run") => Some(Build),
        ("cargo", ["test", ..])
        | ("go", ["test", ..])
        | ("node", ["--test", ..])
        | ("python" | "python3", ["-m", "unittest" | "pytest", ..])
        | ("pytest" | "py.test", _) => Some(Test),
        ("cargo", ["build" | "check", ..]) | ("go", ["build", ..]) => Some(Build),
        ("cargo", ["fmt", ..]) if args.contains(&"--check") => Some(Lint),
        ("cargo", ["clippy", ..]) | ("go", ["vet", ..]) => Some(Lint),
        ("npm" | "pnpm" | "yarn" | "bun", ["run", script, ..])
        | ("pnpm" | "yarn", [script, ..]) => match *script {
            "test" => Some(Test),
            "build" => Some(Build),
            "check" | "lint" | "typecheck" => Some(Lint),
            _ => None,
        },
        ("npm" | "bun", ["test", ..]) => Some(Test),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_checks_after_the_latest_write_count() {
        let mut v = Verification::default();
        let check = json!({"program":"cargo","args":["check"]});
        v.written(&["notes.txt".into(), "README.md".into()]);
        assert_eq!(v.status(), "none");
        v.command(&check, true);
        for _ in 0..2 {
            v.written(&["src/lib.rs".into()]);
            assert_eq!(v.status(), "unverified");
            assert_eq!(v.last_command(), None);
            v.command(&check, true);
            v.written(&["README.md".into()]);
            assert_eq!(v.status(), "verified");
            assert_eq!(v.last_command().as_deref(), Some("cargo check"));
        }
    }

    #[test]
    fn checks_cover_only_their_working_directory() {
        let mut v = Verification::default();
        let test = json!({"program":"go","args":["test","./..."],"cwd":"./api/"});
        let lint = json!({"program":"npm","args":["run","lint"],"cwd":"api-ui"});
        v.written(&["api/main.go".into(), "api-ui/src/index.ts".into()]);
        v.command(&test, true);
        assert_eq!(v.status(), "unverified");
        v.command(&lint, true);
        assert_eq!(v.status(), "verified");
        v.written(&["api-ui/src/index.ts".into()]);
        v.command(&test, true);
        assert_eq!(v.status(), "unverified");
        v.command(&lint, true);
        assert_eq!(v.status(), "verified");
    }

    #[test]
    fn each_failed_check_needs_a_successful_rerun() {
        let mut v = Verification::default();
        let test = json!({"program":"cargo","args":["test","-p","one"]});
        let lint = json!({"program":"cargo","args":["clippy"]});
        v.written(&["lib.rs".into()]);
        v.command(&test, false);
        v.command(&lint, false);
        v.written(&["lib.rs".into()]);
        v.command(&lint, true);
        v.command(&json!({"program":"cargo","args":["test","-p","two"]}), true);
        v.command(&json!({"program":"pwd"}), true);
        assert_eq!(v.status(), "failed");
        assert_eq!(v.last_command().as_deref(), Some("cargo test -p one"));
        v.command(&test, true);
        v.command(&json!({"program":"ls"}), false);
        assert_eq!(v.status(), "verified");
    }

    #[test]
    fn checks_respect_members_targets_and_language() {
        let root = tempfile::tempdir().unwrap();
        let ws = root.path();
        std::fs::write(
            ws.join("Cargo.toml"),
            "[workspace]\nmembers = ['one','two']\ndefault-members=['one']",
        )
        .unwrap();
        for name in ["one", "two"] {
            std::fs::create_dir(ws.join(name)).unwrap();
            std::fs::write(
                ws.join(name).join("Cargo.toml"),
                format!("[package]\nname='{name}'\nversion='1.0.0'"),
            )
            .unwrap();
        }
        let mut v = Verification::default();
        v.bind_workspace(ws);
        v.written(&[
            "one/src/lib.rs".into(),
            "two/tests/integration.rs".into(),
            "two/src/main.rs".into(),
        ]);
        v.command(&command("cargo test --offline"), true);
        assert_eq!(
            v.pending_files(),
            ["two/src/main.rs", "two/tests/integration.rs"]
        );
        assert!(v.guidance().contains("-p two"));
        v.command(&command("cargo check --workspace --exclude two"), true);
        v.command(&command("cargo test --lib -p two"), true);
        assert_eq!(v.pending_files().len(), 2);
        v.command(&command("cargo check --manifest-path two/Cargo.toml"), true);
        assert_eq!(v.pending_files(), ["two/tests/integration.rs"]);
        v.command(
            &command("cargo test --package=two --test integration"),
            true,
        );
        assert_eq!(v.status(), "verified");
        v.written(&["main.go".into(), "main.py".into(), "app.js".into()]);
        v.command(&command("npm test"), true);
        assert_eq!(v.pending_files(), ["main.go", "main.py"]);
        v.command(&command("go test ./..."), true);
        assert_eq!(v.pending_files(), ["main.py"]);
        v.command(&command("pytest"), true);
        assert_eq!(v.status(), "verified");
    }

    #[test]
    fn background_checks_must_start_after_the_write_and_only_count_once() {
        let mut v = Verification::default();
        let check = command("cargo check");
        v.start_background("early", &check);
        v.written(&["src/lib.rs".into()]);
        v.finish_background("early", 0);
        assert_eq!(v.status(), "unverified");
        v.start_background("latest", &check);
        v.finish_background("latest", 0);
        assert_eq!(v.status(), "verified");
        v.written(&["src/lib.rs".into()]);
        v.finish_background("latest", 0);
        assert_eq!(v.status(), "unverified");
    }

    #[test]
    fn target_filters_do_not_clear_other_binaries_or_examples() {
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(
            ws.path().join("Cargo.toml"),
            "[package]\nname='one'\nversion='0.1.0'",
        )
        .unwrap();
        let mut v = Verification::default();
        v.bind_workspace(ws.path());
        v.written(&[
            "src/bin/gui.rs".into(),
            "examples/demo.rs".into(),
            "tests/api.rs".into(),
        ]);
        v.command(&command("cargo check --bin cli"), true);
        assert_eq!(v.pending_files().len(), 3);
        v.command(&command("cargo test --example other"), true);
        assert_eq!(v.pending_files().len(), 3);
        v.command(&command("cargo check --bin gui"), true);
        assert_eq!(v.pending_files(), ["examples/demo.rs", "tests/api.rs"]);
        v.command(&command("cargo check --all-targets"), true);
        assert_eq!(v.status(), "verified");
    }

    #[test]
    fn narrow_checks_cannot_clear_unrelated_changes() {
        for line in [
            "cargo test -p corelib",
            "cargo check --package=corelib",
            "cargo test --workspace --exclude ui",
            "cargo fmt --all -- --check",
            "cargo test --manifest-path corelib/Cargo.toml",
        ] {
            let mut v = Verification::default();
            v.written(&["ui/src/lib.rs".into()]);
            v.command(&command(line), true);
            assert_eq!(v.status(), "unverified", "{line}");
            assert_eq!(v.last_command().as_deref(), Some(line));
        }
    }

    #[test]
    fn queries_and_shell_text_are_not_verification() {
        for line in [
            "pwd",
            "ls",
            "git status",
            "echo cargo test",
            "sh -c cargo test",
            "cargo --version",
            "cargo test --help",
            "cargo test -- --list",
            "cargo fmt",
            "go test -list .",
            "go build -n",
            "npm test -v",
            "npm run dev",
            "node script.js --test",
            "python3 -c unittest",
            "pytest --collect-only",
            "pytest --fixtures",
        ] {
            let mut v = Verification::default();
            v.written(&["src/app.rs".into()]);
            v.command(&command(line), true);
            assert_eq!(v.status(), "unverified", "{line}");
            assert_eq!(v.last_command(), None, "{line}");
        }
    }

    fn command(line: &str) -> serde_json::Value {
        let mut words = line.split_whitespace();
        json!({"program":words.next().unwrap(),"args":words.collect::<Vec<_>>()})
    }

    #[test]
    fn project_checks_are_recognized() {
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(
            ws.path().join("Cargo.toml"),
            "[package]\nname='one'\nversion='0.1.0'",
        )
        .unwrap();
        for line in [
            "cargo test --offline -p one",
            "cargo +stable --offline test",
            "cargo check",
            "cargo.exe build",
            "cargo build",
            "cargo clippy -- -D warnings",
            "go test ./...",
            "go test -v",
            "node --test math.test.ts",
            "npm test",
            "npm run typecheck",
            "pnpm lint",
            "yarn build",
            "bun run check",
            "python3 -m unittest",
            "python -m pytest",
            "pytest -q",
        ] {
            let mut v = Verification::default();
            v.bind_workspace(ws.path());
            v.written(&["src/app".into()]);
            v.command(&command(line), true);
            assert_eq!(v.status(), "verified", "{line}");
            assert_eq!(v.last_command().as_deref(), Some(line));
        }
    }
}
