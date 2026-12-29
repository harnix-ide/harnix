//! L1 内部模块宿主与示例模块（V1 仅静态链接 trait 解耦，见 D05 / D39）。

use harnix_editor::EditorDocument;

use crate::commands::{CommandRegistry, CommandSpec};
use crate::i18n::{Locale, TextKey};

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

/// L1 内部模块宿主：管理所有内置 L1 模块及其注册的命令。
pub struct ModuleHost {
    modules: Vec<Box<dyn L1Module>>,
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
            if let Some(output) = module.execute(command_id, doc, locale) {
                return Some(output);
            }
        }
        None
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
}
