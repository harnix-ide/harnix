use serde_json::Value;
use std::collections::HashSet;
use std::path::{Component, PathBuf};

#[derive(Default)]
pub(super) struct Verification {
    pending: HashSet<PathBuf>,
    failures: Vec<Check>,
    last_success: Option<String>,
}

#[derive(PartialEq)]
struct Check {
    cwd: PathBuf,
    kind: Kind,
    argv: Vec<String>,
}

#[derive(PartialEq)]
enum Kind {
    Test,
    Build,
    Lint,
}

impl Verification {
    pub(super) fn written(&mut self, paths: &[String]) {
        // 按工具调用顺序记录，同一批里先检查再写也要重验。
        for path in paths {
            if !path.ends_with(".md") && !path.ends_with(".txt") {
                self.pending.insert(relative_path(path));
                self.last_success = None;
            }
        }
    }

    pub(super) fn command(&mut self, args: &Value, ok: bool) {
        let Some(check) = Check::parse(args) else {
            return;
        };
        // 只重置同目录、同参数的结果，避免另一组测试通过后掩盖失败。
        self.failures.retain(|failed| failed != &check);
        if ok {
            self.pending.retain(|path| !path.starts_with(&check.cwd));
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
        for line in [
            "cargo test --offline -p one",
            "cargo +stable --offline test",
            "cargo check",
            "cargo.exe build",
            "cargo build",
            "cargo fmt --all -- --check",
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
            v.written(&["src/app".into()]);
            v.command(&command(line), true);
            assert_eq!(v.status(), "verified", "{line}");
            assert_eq!(v.last_command().as_deref(), Some(line));
        }
    }
}
