//! L1 内部模块宿主与示例模块（V1 仅静态链接 trait 解耦，见 D05 / D39）。

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use harnix_editor::EditorDocument;

use crate::commands::{CommandRegistry, CommandSpec};
use crate::i18n::{Locale, TextKey};

const MAX_BUDGET_WARNINGS: usize = 32;
const OVER_BUDGET_THROTTLE_COUNT: u32 = 3;
const OVER_BUDGET_WINDOW: Duration = Duration::from_secs(5);
const THROTTLE_COOLDOWN: Duration = Duration::from_secs(5);

/// L1 模块运行耗时统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct L1ModuleStats {
    pub calls: u64,
    pub over_budget_calls: u64,
    pub last_duration_us: u64,
    pub max_duration_us: u64,
    pub throttled_calls: u64,
}

/// L1 模块超预算告警记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L1BudgetWarning {
    pub module_id: String,
    pub command_id: String,
    pub elapsed_us: u64,
    pub budget_us: u64,
}

/// L1 内部模块重编译清单项（用于 IDE 升级核对）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L1RecompileEntry {
    pub ide_version: String,
    pub rust_version: String,
    pub module_id: String,
    pub crate_name: String,
    pub command_ids: Vec<String>,
}

#[derive(Default)]
struct ModuleRuntimeState {
    stats: BTreeMap<String, L1ModuleStats>,
    consecutive_over: BTreeMap<String, (u32, Instant)>,
    throttled_until: BTreeMap<String, Instant>,
    warnings: VecDeque<L1BudgetWarning>,
}

/// L1 内部模块标准接口：声明热路径调用预算并向工作台注册命令。
pub trait L1Module {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn hot_path_budget_us(&self) -> u64;
    fn register_commands(&self, registry: &mut CommandRegistry);
    fn execute(
        &self,
        command_id: &str,
        doc: Option<&EditorDocument>,
        locale: Locale,
    ) -> Option<String>;
}

/// 首个跑通的 L1 内部模块：统计当前打开文档的行数、词数、字节数与脏状态。
#[derive(Debug, Default)]
pub struct WordStatsModule;

impl L1Module for WordStatsModule {
    fn id(&self) -> &'static str {
        "harnix.module.word_stats"
    }

    fn name(&self) -> &'static str {
        "文档字数与行统计模块"
    }

    fn hot_path_budget_us(&self) -> u64 {
        0 // 仅按命令触发，不在 60fps 热路径每帧调用
    }

    fn register_commands(&self, registry: &mut CommandRegistry) {
        registry.register(CommandSpec {
            id: "module.word_stats.run",
            title_key: TextKey::WordStatsCmd,
            shortcut_hint: "L1",
            source_module: self.id(),
        });
    }

    fn execute(
        &self,
        command_id: &str,
        doc: Option<&EditorDocument>,
        locale: Locale,
    ) -> Option<String> {
        if command_id != "module.word_stats.run" {
            return None;
        }
        let Some(doc) = doc else {
            return Some(match locale {
                Locale::ZhCn => "当前未打开文档".to_string(),
                Locale::EnUs => "No active document".to_string(),
            });
        };

        let lines = doc.line_count();
        let bytes = doc.byte_len();
        let words = if bytes <= 1024 * 1024 {
            doc.export_string().split_whitespace().count()
        } else {
            // 超大文件不导出全文，只汇报行数与字节数
            0
        };
        let dirty = doc.is_dirty();
        Some(match locale {
            Locale::ZhCn => format!(
                "[L1: {}] 行数: {} | 词数: {} | 字节: {} | 修改中: {}",
                self.id(),
                lines,
                words,
                bytes,
                if dirty { "是" } else { "否" }
            ),
            Locale::EnUs => format!(
                "[L1: {}] lines: {} | words: {} | bytes: {} | dirty: {}",
                self.id(),
                lines,
                words,
                bytes,
                dirty
            ),
        })
    }
}

/// L1 内部模块宿主：管理所有内置 L1 模块及其注册的命令与调用预算监控。
pub struct ModuleHost {
    modules: Vec<Box<dyn L1Module>>,
    runtime: Mutex<ModuleRuntimeState>,
}

impl Default for ModuleHost {
    fn default() -> Self {
        Self::with_builtin_modules()
    }
}

impl ModuleHost {
    pub fn with_builtin_modules() -> Self {
        Self {
            modules: vec![Box::new(WordStatsModule)],
            runtime: Mutex::new(ModuleRuntimeState::default()),
        }
    }

    /// 供测试或扩展注入自定义 L1 模块集合。
    pub fn from_modules(modules: Vec<Box<dyn L1Module>>) -> Self {
        Self {
            modules,
            runtime: Mutex::new(ModuleRuntimeState::default()),
        }
    }

    pub fn register_all(&self, registry: &mut CommandRegistry) {
        for module in &self.modules {
            module.register_commands(registry);
        }
    }

    pub fn dispatch(
        &self,
        command_id: &str,
        doc: Option<&EditorDocument>,
        locale: Locale,
    ) -> Option<String> {
        for module in &self.modules {
            let id = module.id();
            let budget_us = module.hot_path_budget_us();
            if budget_us > 0 {
                let mut rt = self.runtime.lock().unwrap();
                if let Some(&until) = rt.throttled_until.get(id)
                    && Instant::now() < until
                {
                    rt.stats.entry(id.to_string()).or_default().throttled_calls += 1;
                    return Some(match locale {
                        Locale::ZhCn => format!("[L1: {id}] 连续超预算，已暂时限流"),
                        Locale::EnUs => format!("[L1: {id}] throttled after exceeding budget"),
                    });
                }
            }

            let start = Instant::now();
            let Some(output) = module.execute(command_id, doc, locale) else {
                continue;
            };
            let elapsed_us = start.elapsed().as_micros() as u64;

            let mut rt = self.runtime.lock().unwrap();
            let stats = rt.stats.entry(id.to_string()).or_default();
            stats.calls += 1;
            stats.last_duration_us = elapsed_us;
            stats.max_duration_us = stats.max_duration_us.max(elapsed_us);
            if budget_us > 0 && elapsed_us > budget_us {
                stats.over_budget_calls += 1;
                if rt.warnings.len() >= MAX_BUDGET_WARNINGS {
                    rt.warnings.pop_front();
                }
                rt.warnings.push_back(L1BudgetWarning {
                    module_id: id.to_string(),
                    command_id: command_id.to_string(),
                    elapsed_us,
                    budget_us,
                });
                let now = Instant::now();
                let entry = rt
                    .consecutive_over
                    .entry(id.to_string())
                    .or_insert((0, now));
                if now.saturating_duration_since(entry.1) > OVER_BUDGET_WINDOW {
                    *entry = (1, now);
                } else {
                    entry.0 += 1;
                    entry.1 = now;
                }
                if entry.0 >= OVER_BUDGET_THROTTLE_COUNT {
                    entry.0 = 0;
                    rt.throttled_until
                        .insert(id.to_string(), now + THROTTLE_COOLDOWN);
                }
            } else if budget_us > 0 {
                rt.consecutive_over.remove(id);
            }
            return Some(output);
        }
        None
    }

    pub fn module_stats(&self, module_id: &str) -> L1ModuleStats {
        self.runtime
            .lock()
            .unwrap()
            .stats
            .get(module_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn budget_warnings(&self) -> Vec<L1BudgetWarning> {
        self.runtime
            .lock()
            .unwrap()
            .warnings
            .iter()
            .cloned()
            .collect()
    }

    /// 生成当前已注册 L1 模块的重编译清单。
    pub fn recompile_manifest(
        &self,
        ide_version: &str,
        rust_version: &str,
    ) -> Vec<L1RecompileEntry> {
        let mut reg = CommandRegistry::with_core_defaults();
        self.register_all(&mut reg);
        self.modules
            .iter()
            .map(|m| {
                let id = m.id();
                let mut command_ids: Vec<String> = reg
                    .all()
                    .iter()
                    .filter(|c| c.source_module == id)
                    .map(|c| c.id.to_string())
                    .collect();
                command_ids.sort();
                L1RecompileEntry {
                    ide_version: ide_version.to_string(),
                    rust_version: rust_version.to_string(),
                    module_id: id.to_string(),
                    crate_name: "harnix-workspace".to_string(),
                    command_ids,
                }
            })
            .collect()
    }

    /// 输出 Markdown 表格格式的 L1 重编译清单。
    pub fn render_recompile_markdown(&self, ide_version: &str, rust_version: &str) -> String {
        let mut out = String::from(
            "| IDE 版本 | Rust | 模块 | 所属 crate | 命令 |\n| --- | --- | --- | --- | --- |\n",
        );
        for item in self.recompile_manifest(ide_version, rust_version) {
            out.push_str(&format!(
                "| {} | {} | `{}` | `{}` | `{}` |\n",
                item.ide_version,
                item.rust_version,
                item.module_id,
                item.crate_name,
                item.command_ids.join(", ")
            ));
        }
        out
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn summaries(&self) -> Vec<(&'static str, &'static str, u64)> {
        self.modules
            .iter()
            .map(|m| (m.id(), m.name(), m.hot_path_budget_us()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_stats_l1_module_registers_and_computes_stats() {
        let host = ModuleHost::with_builtin_modules();
        let mut reg = CommandRegistry::with_core_defaults();
        host.register_all(&mut reg);

        assert!(reg.all().iter().any(|c| c.id == "module.word_stats.run"));

        let doc = EditorDocument::from_text("hello world\nharnix editor");
        let summary = host
            .dispatch("module.word_stats.run", Some(&doc), Locale::ZhCn)
            .expect("module handled command");
        assert!(summary.contains("行数: 2"));
        assert!(summary.contains("词数: 4"));
    }

    #[test]
    fn l1_stays_local() {
        use crate::commands::{
            CommandExecutionSide, CommandOwner, DynamicCommand, DynamicCommands,
        };
        use crate::keymap::Keymap;

        let host = ModuleHost::with_builtin_modules();
        let doc = EditorDocument::from_text("alpha beta gamma\ndelta epsilon");
        let word_count_before = host
            .dispatch("module.word_stats.run", Some(&doc), Locale::ZhCn)
            .unwrap();

        // 注册并随后撤下插件动态命令和建议键位，不应影响静态 L1 模块本地执行
        let mut dynamic = DynamicCommands::default();
        let mut keys = Keymap::default_platform();
        let owner = CommandOwner {
            workspace: "/ws".into(),
            plugin_id: "acme.review".into(),
            instance_id: "inst-1".into(),
            generation: 1,
        };
        let cmd = DynamicCommand {
            full_name: "acme.review:check".into(),
            owner: owner.clone(),
            title: "评审".into(),
            source_label: "本地导入".into(),
            default_key: Some("Ctrl+Alt+K".into()),
            side: CommandExecutionSide::Server,
        };
        dynamic.replace(vec![cmd.clone()]).unwrap();
        let _ = keys.replace_suggestions(&[cmd]);
        dynamic.remove_owner(&owner);
        keys.remove_owner(&owner);

        let word_count_after = host
            .dispatch("module.word_stats.run", Some(&doc), Locale::ZhCn)
            .unwrap();
        assert_eq!(word_count_after, word_count_before);
    }

    struct SlowBudgetModule;

    impl L1Module for SlowBudgetModule {
        fn id(&self) -> &'static str {
            "harnix.module.slow_test"
        }

        fn name(&self) -> &'static str {
            "慢模块测试"
        }

        fn hot_path_budget_us(&self) -> u64 {
            1
        }

        fn register_commands(&self, registry: &mut CommandRegistry) {
            registry.register(CommandSpec {
                id: "module.slow_test.run",
                title_key: TextKey::WordStatsCmd,
                shortcut_hint: "L1",
                source_module: self.id(),
            });
        }

        fn execute(
            &self,
            command_id: &str,
            _doc: Option<&EditorDocument>,
            _locale: Locale,
        ) -> Option<String> {
            if command_id != "module.slow_test.run" {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
            Some("ok".into())
        }
    }

    #[test]
    fn budget_warning_throttling_and_recompile_manifest() {
        let host = ModuleHost::from_modules(vec![Box::new(SlowBudgetModule)]);
        for _ in 0..3 {
            assert_eq!(
                host.dispatch("module.slow_test.run", None, Locale::ZhCn)
                    .as_deref(),
                Some("ok")
            );
        }
        let throttled = host
            .dispatch("module.slow_test.run", None, Locale::ZhCn)
            .unwrap();
        assert!(throttled.contains("限流"));
        let stats = host.module_stats("harnix.module.slow_test");
        assert_eq!(stats.calls, 3);
        assert_eq!(stats.over_budget_calls, 3);
        assert_eq!(stats.throttled_calls, 1);
        assert_eq!(host.budget_warnings().len(), 3);

        let builtin = ModuleHost::with_builtin_modules();
        let md = builtin.render_recompile_markdown("0.3.2", "1.100.1");
        assert!(md.contains("harnix.module.word_stats"));
        assert!(md.contains("module.word_stats.run"));
    }
}
