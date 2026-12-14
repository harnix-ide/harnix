//! IME 适配层：收敛 `rune::Ime` 与 `rune::Clause` 到 Harnix 自有状态。

use std::ops::Range;

use rune::{Clause, Color, Ime, Span};

/// 自有 IME 事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnixImeEvent {
    Preedit {
        text: String,
        cursor: Option<(usize, usize)>,
        clauses: Vec<HarnixClause>,
    },
    Commit(String),
    Select(Range<usize>),
    Enabled,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnixClause {
    pub range: Range<usize>,
    pub target: bool,
}

impl From<&Ime> for HarnixImeEvent {
    fn from(ev: &Ime) -> Self {
        match ev {
            Ime::Preedit(text, cursor, clauses) => Self::Preedit {
                text: text.clone(),
                cursor: *cursor,
                clauses: clauses
                    .iter()
                    .map(|c: &Clause| HarnixClause {
                        range: c.range(),
                        target: c.is_target(),
                    })
                    .collect(),
            },
            Ime::Commit(text) => Self::Commit(text.clone()),
            Ime::Select(range) => Self::Select(range.clone()),
            Ime::Enabled => Self::Enabled,
            Ime::Disabled => Self::Disabled,
        }
    }
}

/// 编辑器正在组合中的临时输入态（上屏前绝不污染文档撤销栈）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreeditState {
    pub text: String,
    pub cursor: Option<(usize, usize)>,
    pub clauses: Vec<HarnixClause>,
    pub active_events: u64,
    pub commit_count: u64,
}

impl PreeditState {
    pub fn is_active(&self) -> bool {
        !self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = None;
        self.clauses.clear();
    }

    /// 把组合态拼入当前可见行并在预编辑片段生成下划线/目标子句强调 Span。
    pub fn compose_visible_line(
        &self,
        visible_line: &str,
        cursor_col_bytes: usize,
        base_color: Color,
        clause_color: Color,
        target_clause_color: Color,
    ) -> (String, Vec<Span>, usize) {
        let split = cursor_col_bytes.min(visible_line.len());
        let mut out = String::with_capacity(visible_line.len() + self.text.len());
        out.push_str(&visible_line[..split]);
        let preedit_start = out.len();
        out.push_str(&self.text);
        let preedit_end = out.len();
        out.push_str(&visible_line[split..]);

        let mut spans = Vec::new();
        if preedit_start > 0 {
            spans.push(Span::new(0, preedit_start).color(base_color));
        }

        if self.clauses.is_empty() {
            if preedit_end > preedit_start {
                spans.push(
                    Span::new(preedit_start, preedit_end)
                        .color(clause_color)
                        .underline(clause_color),
                );
            }
        } else {
            for clause in &self.clauses {
                let s = (preedit_start + clause.range.start).min(preedit_end);
                let e = (preedit_start + clause.range.end).min(preedit_end);
                if s < e {
                    let col = if clause.target {
                        target_clause_color
                    } else {
                        clause_color
                    };
                    spans.push(Span::new(s, e).color(col).underline(col));
                }
            }
        }

        if preedit_end < out.len() {
            spans.push(Span::new(preedit_end, out.len()).color(base_color));
        }

        let caret_in_preedit = self
            .cursor
            .map(|(_, end)| end.min(self.text.len()))
            .unwrap_or(self.text.len());
        (out, spans, preedit_start + caret_in_preedit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_jp_kr_preedit_composes_without_dropping_or_misplacing_caret() {
        let base = Color::WHITE;
        let clause = Color {
            r: 0.3,
            g: 0.6,
            b: 1.0,
            a: 1.0,
        };
        let target = Color {
            r: 0.9,
            g: 0.7,
            b: 0.2,
            a: 1.0,
        };

        // 1. 简体中文拼音组合态（尾光标位置紧跟组合串后）
        let mut zh = PreeditState {
            text: "nihao".to_string(),
            cursor: Some((5, 5)),
            clauses: vec![],
            active_events: 1,
            commit_count: 0,
        };
        let (composed, spans, caret) = zh.compose_visible_line("ab", 1, base, clause, target);
        assert_eq!(composed, "anihaob");
        assert_eq!(caret, 6);
        assert_eq!(spans.len(), 3);

        // 2. 日文假名带目标转换子句（target=true）与韩文组合串
        let jp = PreeditState {
            text: "きょうは".to_string(),
            cursor: Some((0, 6)),
            clauses: vec![
                HarnixClause {
                    range: 0..6,
                    target: true,
                },
                HarnixClause {
                    range: 6..12,
                    target: false,
                },
            ],
            active_events: 2,
            commit_count: 0,
        };
        let (jp_out, jp_spans, jp_caret) = jp.compose_visible_line("X", 1, base, clause, target);
        assert_eq!(jp_out, "Xきょうは");
        assert_eq!(jp_caret, 7);
        assert!(jp_spans.len() >= 2);

        let kr = PreeditState {
            text: "한글".to_string(),
            cursor: Some((6, 6)),
            clauses: vec![],
            active_events: 3,
            commit_count: 0,
        };
        let (kr_out, _, kr_caret) = kr.compose_visible_line("", 0, base, clause, target);
        assert_eq!(kr_out, "한글");
        assert_eq!(kr_caret, "한글".len());

        zh.clear();
        assert!(!zh.is_active());
    }
}
