//! IME 适配层：把 `rune::Ime` 与 `rune::Clause` 收敛在本地边界内，
//! 向上层只暴露 Harnix 自有类型（符合 D08 / R17 隔离要求）。

use std::ops::Range;

use rune::{Clause, Color, Ime, Span};

/// 自有 IME 事件类型（公共签名不泄露上游 `rune::Ime`）。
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

/// 编辑器正在进行的组合态（未上屏文字不写进文档 rope）。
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

    /// 把组合态拼入当前可见行文本并生成对应的下划线 Span（普通组合细线，目标 Clause 粗亮线）。
    /// `cursor_col_bytes` 为光标在该可见片段内的字节偏移。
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
                        .color(target_clause_color)
                        .underline(target_clause_color),
                );
            }
        } else {
            for clause in &self.clauses {
                let s = (preedit_start + clause.range.start).min(preedit_end);
                let e = (preedit_start + clause.range.end).min(preedit_end);
                if s < e {
                    let color = if clause.target {
                        target_clause_color
                    } else {
                        clause_color
                    };
                    let mut span = Span::new(s, e).color(color).underline(color);
                    if clause.target {
                        span = span.bold();
                    }
                    spans.push(span);
                }
            }
        }

        if preedit_end < out.len() {
            spans.push(Span::new(preedit_end, out.len()).color(base_color));
        }

        // 计算组合态内光标（或末尾）相对显示字符串的字节偏移，用于绘制光标与定位候选窗。
        let caret_in_preedit = self
            .cursor
            .map(|(_, end)| end.min(self.text.len()))
            .unwrap_or(self.text.len());
        (out, spans, preedit_start + caret_in_preedit)
    }
}
