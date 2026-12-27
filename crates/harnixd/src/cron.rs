//! 本地 Cron 定时自动化调度器：零外部依赖 5 字段 Cron 表达式解析、持久化任务表与后台触发器。
//!
//! 持久化文件：`<runtime_dir>/automations.json`（Unix 下 0600 权限，原子落盘）。
//! 支持标准 5 字段 UTC 表达式：`分 时 日 月 周`（支持 `*`、`*/n`、`a-b`、`a-b/n`、`a,b`，周日支持 `0` 或 `7`）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::agent::{HeadlessAgentRunOptions, run_headless_agent_task};

const AUTOMATIONS_FILENAME: &str = "automations.json";

fn cron_store_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 解析后的 5 字段 Cron 调度表达式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minutes: [bool; 60],
    hours: [bool; 24],
    days_of_month: [bool; 32], // 1..=31
    months: [bool; 13],        // 1..=12
    days_of_week: [bool; 7],   // 0=Sun .. 6=Sat
    dom_wildcard: bool,
    dow_wildcard: bool,
}

/// 拆分后的 UTC 日历时间（精确到分钟）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcDateTime {
    pub year: i32,
    pub month: u8,   // 1..=12
    pub day: u8,     // 1..=31
    pub hour: u8,    // 0..=23
    pub minute: u8,  // 0..=59
    pub weekday: u8, // 0=Sun .. 6=Sat
}

impl UtcDateTime {
    /// 基于 Howard Hinnant 算法从 Unix 秒数计算 UTC 年月日时分与星期，零外部依赖。
    pub fn from_unix_secs(secs: u64) -> Self {
        let total_minutes = secs / 60;
        let minute = (total_minutes % 60) as u8;
        let total_hours = total_minutes / 60;
        let hour = (total_hours % 24) as u8;
        let days = (total_hours / 24) as i64;
        // 1970-01-01 是星期四（4）
        let weekday = ((days + 4).rem_euclid(7)) as u8;

        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64; // [0, 146096]
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
        let mp = (5 * doy + 2) / 153; // [0, 11]
        let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
        let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
        let year = (y + i64::from(m <= 2)) as i32;

        Self {
            year,
            month: m as u8,
            day: d as u8,
            hour,
            minute,
            weekday,
        }
    }
}

fn parse_cron_field(
    raw: &str,
    min: usize,
    max: usize,
    map_seven_to_zero: bool,
    out: &mut [bool],
) -> Result<bool, String> {
    let field = raw.trim();
    if field.is_empty() {
        return Err("Cron 字段不能为空".to_string());
    }
    let is_wildcard = field == "*";
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("非法 Cron 子项: `{field}`"));
        }
        let (range_part, step) = if let Some((lhs, rhs)) = part.split_once('/') {
            let s = rhs
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("非法步长: `{part}`"))?;
            if s == 0 {
                return Err(format!("Cron 步长不能为 0: `{part}`"));
            }
            (lhs.trim(), s)
        } else {
            (part, 1usize)
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let sa = a
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("非法区间起点: `{part}`"))?;
            let sb = b
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("非法区间终点: `{part}`"))?;
            (sa, sb)
        } else {
            let v = range_part
                .parse::<usize>()
                .map_err(|_| format!("非法 Cron 数值: `{part}`"))?;
            if part.contains('/') { (v, max) } else { (v, v) }
        };

        let upper_allowed = if map_seven_to_zero { 7 } else { max };
        if start < min || end > upper_allowed || start > end {
            return Err(format!(
                "Cron 数值越界 `{part}`（允许范围 {min}..={upper_allowed}）"
            ));
        }

        let mut cur = start;
        while cur <= end {
            let idx = if map_seven_to_zero && cur == 7 {
                0
            } else {
                cur
            };
            if idx < out.len() {
                out[idx] = true;
            }
            cur = cur.saturating_add(step);
        }
    }
    Ok(is_wildcard)
}

impl CronSchedule {
    /// 解析标准 5 字段 Cron 表达式（`分 时 日 月 周`）。
    pub fn parse(expr: &str) -> Result<Self, String> {
        let parts: Vec<&str> = expr.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "Cron 表达式必须为 5 个字段（分 时 日 月 周），当前收到 {} 个: `{expr}`",
                parts.len()
            ));
        }
        let mut minutes = [false; 60];
        let mut hours = [false; 24];
        let mut days_of_month = [false; 32];
        let mut months = [false; 13];
        let mut days_of_week = [false; 7];

        parse_cron_field(parts[0], 0, 59, false, &mut minutes)?;
        parse_cron_field(parts[1], 0, 23, false, &mut hours)?;
        let dom_wildcard = parse_cron_field(parts[2], 1, 31, false, &mut days_of_month)?;
        parse_cron_field(parts[3], 1, 12, false, &mut months)?;
        let dow_wildcard = parse_cron_field(parts[4], 0, 6, true, &mut days_of_week)?;

        Ok(Self {
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
            dom_wildcard,
            dow_wildcard,
        })
    }

    /// 判断给定的 UTC 时间是否命中该 Cron 计划（遵循 Vixie cron：日和周均非 `*` 时取并集）。
    pub fn matches(&self, dt: UtcDateTime) -> bool {
        if !self.minutes[dt.minute as usize]
            || !self.hours[dt.hour as usize]
            || !self.months[dt.month as usize]
        {
            return false;
        }
        let dom_ok = self.days_of_month[dt.day as usize];
        let dow_ok = self.days_of_week[dt.weekday as usize];
        if !self.dom_wildcard && !self.dow_wildcard {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }
}

/// 单条持久化定时自动化任务定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronAutomation {
    pub id: String,
    pub name: String,
    /// 5 字段 UTC Cron 表达式（如 `0 9 * * 1-5`）。
    pub schedule: String,
    pub workspace: String,
    pub prompt: String,
    #[serde(default = "default_exec_mode")]
    pub mode: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_egress")]
    pub egress_mode: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 上次触发对应的 Unix 分钟槽（`unix_secs / 60`），防止同一分钟内重复触发。
    #[serde(default)]
    pub last_run_minute: u64,
    #[serde(default)]
    pub last_run_ms: u64,
    #[serde(default)]
    pub last_status: String,
    #[serde(default)]
    pub last_summary: String,
}

fn default_exec_mode() -> String {
    "execute".to_string()
}

fn default_egress() -> String {
    "local_only".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CronStoreFile {
    #[serde(default)]
    automations: Vec<CronAutomation>,
}

/// `<runtime_dir>/automations.json` 持久化管理器。
pub struct CronStore {
    path: PathBuf,
}

impl CronStore {
    pub fn new(runtime_dir: &Path) -> Self {
        Self {
            path: runtime_dir.join(AUTOMATIONS_FILENAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn list(&self) -> io::Result<Vec<CronAutomation>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&self.path)?;
        let parsed: CronStoreFile = serde_json::from_str(&raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(parsed.automations)
    }

    pub fn save_all(&self, items: &[CronAutomation]) -> io::Result<()> {
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_vec_pretty(&CronStoreFile {
            automations: items.to_vec(),
        })
        .map_err(io::Error::other)?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .path
            .with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
        fs::write(&tmp, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// 校验表达式并新增一条定时自动化任务。
    pub fn add(&self, mut job: CronAutomation) -> Result<CronAutomation, String> {
        CronSchedule::parse(&job.schedule)?;
        if job.name.trim().is_empty() {
            return Err("定时任务名称不能为空".to_string());
        }
        if job.workspace.trim().is_empty() {
            return Err("定时任务 workspace 不能为空".to_string());
        }
        if job.prompt.trim().is_empty() {
            return Err("定时任务 prompt 不能为空".to_string());
        }
        if harnix_agent::ExecutionMode::parse_str(&job.mode).is_none() {
            return Err(format!(
                "非法定时任务执行模式 `{}`（支持 plan / advisor / execute / full）",
                job.mode
            ));
        }
        if harnix_agent::DataEgressMode::parse_str(&job.egress_mode).is_none() {
            return Err(format!(
                "非法定时任务出境模式 `{}`（支持 local_only / client_proxy / cloud_direct）",
                job.egress_mode
            ));
        }
        let _guard = cron_store_lock().lock().unwrap_or_else(|e| e.into_inner());
        if job.id.trim().is_empty() {
            let now = now_unix_ms();
            job.id = format!("cron-{now}");
        }
        let mut items = self
            .list()
            .map_err(|e| format!("读取定时任务列表失败: {e}"))?;
        if items.iter().any(|x| x.id == job.id) {
            return Err(format!("定时任务 ID `{}` 已存在", job.id));
        }
        items.push(job.clone());
        self.save_all(&items)
            .map_err(|e| format!("保存定时任务列表失败: {e}"))?;
        Ok(job)
    }

    /// 按 ID 删除定时任务；返回是否找到并删除。
    pub fn remove(&self, id: &str) -> Result<bool, String> {
        let _guard = cron_store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self
            .list()
            .map_err(|e| format!("读取定时任务列表失败: {e}"))?;
        let before = items.len();
        items.retain(|x| x.id != id);
        if items.len() == before {
            return Ok(false);
        }
        self.save_all(&items)
            .map_err(|e| format!("保存定时任务列表失败: {e}"))?;
        Ok(true)
    }

    /// 查找在 `now_unix_secs` 所在分钟内应触发的任务，并原子更新它们的 `last_run_minute` 防止重复执行。
    pub fn claim_due_jobs(&self, now_unix_secs: u64) -> io::Result<Vec<CronAutomation>> {
        let _guard = cron_store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let minute_slot = now_unix_secs / 60;
        let dt = UtcDateTime::from_unix_secs(now_unix_secs);
        let mut items = self.list()?;
        let mut due = Vec::new();
        let mut changed = false;

        for item in &mut items {
            if !item.enabled || item.last_run_minute == minute_slot {
                continue;
            }
            let Ok(sched) = CronSchedule::parse(&item.schedule) else {
                continue;
            };
            if sched.matches(dt) {
                item.last_run_minute = minute_slot;
                item.last_run_ms = now_unix_secs.saturating_mul(1000);
                item.last_status = "running".to_string();
                due.push(item.clone());
                changed = true;
            }
        }
        if changed {
            self.save_all(&items)?;
        }
        Ok(due)
    }

    /// 回写单条定时任务的最近一次执行状态与摘要。
    pub fn record_outcome(&self, id: &str, status: &str, summary: &str) -> io::Result<()> {
        let _guard = cron_store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self.list()?;
        if let Some(item) = items.iter_mut().find(|x| x.id == id) {
            item.last_status = status.to_string();
            item.last_summary = summary.chars().take(240).collect();
            item.last_run_ms = now_unix_ms();
            self.save_all(&items)?;
        }
        Ok(())
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 在 `harnixd` 后台启动定时自动化轮询循环，收到关闭信号后平稳退出。
pub fn spawn_cron_scheduler(
    runtime_dir: PathBuf,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(30));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let store = CronStore::new(&runtime_dir);
                    let Ok(due) = store.claim_due_jobs(now_unix_secs()) else {
                        continue;
                    };
                    for job in due {
                        let rt_dir = runtime_dir.clone();
                        tokio::spawn(async move {
                            let mode = harnix_agent::ExecutionMode::parse_str(&job.mode)
                                .unwrap_or(harnix_agent::ExecutionMode::Execute);
                            let egress = harnix_agent::DataEgressMode::parse_str(&job.egress_mode)
                                .unwrap_or(harnix_agent::DataEgressMode::LocalOnly);
                            let res = run_headless_agent_task(HeadlessAgentRunOptions {
                                workspace_root: PathBuf::from(&job.workspace),
                                runtime_dir: rt_dir.clone(),
                                prompt: job.prompt.clone(),
                                provider: job.provider.clone(),
                                model: job.model.clone(),
                                base_url: None,
                                api_key_env: None,
                                egress_mode: egress,
                                mode,
                                role: "implementer".to_string(),
                                out_path: None,
                                require_verification: false,
                                use_saved_credentials: true,
                                session_id: None,
                                image_paths: Vec::new(),
                                output_schema: None,
                                max_budget_usd: None,
                                max_total_tokens: None,
                            })
                            .await;
                            let store = CronStore::new(&rt_dir);
                            match res {
                                Ok(prov) => {
                                    let _ = store.record_outcome(
                                        &job.id,
                                        &prov.status,
                                        prov.assistant_summary.trim(),
                                    );
                                }
                                Err(err) => {
                                    let _ = store.record_outcome(&job.id, "failed", &err);
                                }
                            }
                        });
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_schedule_parses_and_matches_utc_timestamps() {
        // 2026-12-27 09:30:00 UTC 是周日（weekday = 0）
        // Unix timestamp check: 1970-01-01 = 0 (Thu=4)
        // 2026-01-01 00:00 UTC = 1767225600 (Thu=4)
        let dt_2026_jan1 = UtcDateTime::from_unix_secs(1_767_225_600);
        assert_eq!(dt_2026_jan1.year, 2026);
        assert_eq!(dt_2026_jan1.month, 1);
        assert_eq!(dt_2026_jan1.day, 1);
        assert_eq!(dt_2026_jan1.hour, 0);
        assert_eq!(dt_2026_jan1.minute, 0);
        assert_eq!(dt_2026_jan1.weekday, 4);

        let sched_every_15 = CronSchedule::parse("*/15 0 1 1 *").unwrap();
        assert!(sched_every_15.matches(dt_2026_jan1));
        assert!(sched_every_15.matches(UtcDateTime::from_unix_secs(1_767_225_600 + 15 * 60)));
        assert!(!sched_every_15.matches(UtcDateTime::from_unix_secs(1_767_225_600 + 7 * 60)));

        // 周日支持 7 映射到 0
        let sched_sun = CronSchedule::parse("0 0 * * 7").unwrap();
        let sunday = UtcDateTime {
            year: 2026,
            month: 1,
            day: 4,
            hour: 0,
            minute: 0,
            weekday: 0,
        };
        assert!(sched_sun.matches(sunday));
        assert!(!sched_sun.matches(dt_2026_jan1));

        // 非法表达式报错
        assert!(CronSchedule::parse("*/0 * * * *").is_err());
        assert!(CronSchedule::parse("0 25 * * *").is_err());
        assert!(CronSchedule::parse("* * *").is_err());
    }

    #[test]
    fn cron_store_roundtrip_claim_and_remove() {
        let dir = std::env::temp_dir().join(format!(
            "harnix-cron-test-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let store = CronStore::new(&dir);
        let added = store
            .add(CronAutomation {
                id: "daily-check".to_string(),
                name: "每日构建检查".to_string(),
                schedule: "0 0 1 1 *".to_string(),
                workspace: "/tmp/ws".to_string(),
                prompt: "运行 cargo test".to_string(),
                mode: "execute".to_string(),
                provider: String::new(),
                model: String::new(),
                egress_mode: "local_only".to_string(),
                enabled: true,
                last_run_minute: 0,
                last_run_ms: 0,
                last_status: String::new(),
                last_summary: String::new(),
            })
            .unwrap();
        assert_eq!(added.id, "daily-check");
        assert_eq!(store.list().unwrap().len(), 1);

        // 命中 2026-01-01 00:00 UTC 一次，同一分钟第二次不再重复领取
        let due1 = store.claim_due_jobs(1_767_225_600).unwrap();
        assert_eq!(due1.len(), 1);
        let due2 = store.claim_due_jobs(1_767_225_620).unwrap();
        assert!(due2.is_empty());

        store
            .record_outcome("daily-check", "completed", "all tests passed")
            .unwrap();
        let after = store.list().unwrap();
        assert_eq!(after[0].last_status, "completed");
        assert!(store.remove("daily-check").unwrap());
        assert!(store.list().unwrap().is_empty());

        // 非法 mode / egress_mode 在写入前被拦截
        let bad_mode = store.add(CronAutomation {
            id: "bad-mode".to_string(),
            name: "bad".to_string(),
            schedule: "0 * * * *".to_string(),
            workspace: "/tmp/ws".to_string(),
            prompt: "hi".to_string(),
            mode: "invalid_mode".to_string(),
            provider: String::new(),
            model: String::new(),
            egress_mode: "local_only".to_string(),
            enabled: true,
            last_run_minute: 0,
            last_run_ms: 0,
            last_status: String::new(),
            last_summary: String::new(),
        });
        assert!(bad_mode.is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
