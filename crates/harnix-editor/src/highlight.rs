//! 增量语法高亮：Rust/Go 走 `tree-sitter`，Markdown/TOML/JSON 走轻量行词法器，超规模自动降级。
//!
//! 公共接口全部使用自有枚举与结构，不暴露 `tree_sitter` 类型（FR-C14）。

use std::ops::Range;
use std::path::Path;

use tree_sitter::{Node, Parser, Query, QueryCursor, Tree};

use crate::document::EditorDocument;

/// 超出此文件体积（2 MiB）或单行长度（4096 字节）时自动降级高亮（FR-C4）。
pub const HIGHLIGHT_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const HIGHLIGHT_MAX_LINE_BYTES: usize = 4096;

/// 支持的语言识别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LanguageId {
    Rust,
    Go,
    Markdown,
    Toml,
    Json,
    #[default]
    PlainText,
}

impl LanguageId {
    /// 按文件后缀判断语言。
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("rs") => Self::Rust,
            Some("go") => Self::Go,
            Some("md" | "markdown") => Self::Markdown,
            Some("toml") => Self::Toml,
            Some("json") => Self::Json,
            _ => Self::PlainText,
        }
    }
}

/// 语义高亮类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightKind {
    Normal,
    Keyword,
    TypeName,
    Function,
    String,
    Comment,
    Number,
    Macro,
    Operator,
    Heading,
}

/// 行内相对于窗口起点的字节区间着色片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightSpan {
    pub range: Range<usize>,
    pub kind: HighlightKind,
}

/// 文档语法高亮状态机。
pub struct SyntaxHighlighter {
    language: LanguageId,
    parser: Option<Parser>,
    tree: Option<Tree>,
    last_revision: u64,
    cached_source: String,
    degraded: bool,
    plugin_query: Option<Query>,
}

impl SyntaxHighlighter {
    /// 按语言构造高亮器。
    pub fn new(language: LanguageId) -> Self {
        let parser = match language {
            LanguageId::Rust => {
                let mut p = Parser::new();
                let _ = p.set_language(&tree_sitter_rust::LANGUAGE.into());
                Some(p)
            }
            LanguageId::Go => {
                let mut p = Parser::new();
                let _ = p.set_language(&tree_sitter_go::LANGUAGE.into());
                Some(p)
            }
            _ => None,
        };
        Self {
            language,
            parser,
            tree: None,
            last_revision: 0,
            cached_source: String::new(),
            degraded: false,
            plugin_query: None,
        }
    }

    /// 设置或清除插件提供的 Tree-sitter 高亮查询（仅允许 Rust/Go；先编译后替换，失败保留旧规则，`None` 恢复默认）。
    pub fn set_plugin_query(&mut self, source: Option<&str>) -> Result<(), String> {
        let Some(src) = source else {
            self.plugin_query = None;
            return Ok(());
        };
        let ts_lang = match self.language {
            LanguageId::Rust => tree_sitter_rust::LANGUAGE.into(),
            LanguageId::Go => tree_sitter_go::LANGUAGE.into(),
            other => {
                return Err(format!(
                    "插件高亮查询仅支持 Rust 和 Go，当前语言 {other:?} 不受支持"
                ));
            }
        };
        let trimmed = src.trim();
        if trimmed.is_empty() {
            return Err("插件高亮查询不能为空".to_string());
        }
        let compiled =
            Query::new(&ts_lang, trimmed).map_err(|e| format!("编译插件高亮查询失败: {e}"))?;
        self.plugin_query = Some(compiled);
        Ok(())
    }

    pub fn language(&self) -> LanguageId {
        self.language
    }

    pub fn is_degraded(&self) -> bool {
        self.degraded
    }

    /// 同步文档版本，超出安全阈值自动降级并释放 AST。
    pub fn sync_document(&mut self, doc: &EditorDocument) {
        if doc.byte_len() > HIGHLIGHT_MAX_BYTES || !doc.is_stream_done() {
            self.degraded = true;
            self.tree = None;
            self.cached_source.clear();
            return;
        }
        if self.last_revision == doc.revision() && self.tree.is_some() {
            return;
        }

        self.degraded = false;
        self.last_revision = doc.revision();
        if let Some(parser) = self.parser.as_mut() {
            self.cached_source = doc.export_string();
            self.tree = parser.parse(&self.cached_source, None);
        }
    }

    /// 计算某行窗口 `[window_start_byte, window_start_byte + window_text.len())` 内的有序高亮区间。
    pub fn highlight_line_window(
        &self,
        doc_line_start: usize,
        window_text: &str,
        window_byte_offset_in_line: usize,
        full_line_byte_len: usize,
    ) -> (Vec<HighlightSpan>, bool) {
        if window_text.is_empty() {
            return (Vec::new(), self.degraded);
        }
        if self.degraded || full_line_byte_len > HIGHLIGHT_MAX_LINE_BYTES {
            return (
                vec![HighlightSpan {
                    range: 0..window_text.len(),
                    kind: HighlightKind::Normal,
                }],
                true,
            );
        }

        let spans = match self.language {
            LanguageId::Rust | LanguageId::Go => {
                if let Some(ref tree) = self.tree {
                    let abs_start = doc_line_start + window_byte_offset_in_line;
                    let abs_end = abs_start + window_text.len();
                    let mut raw = Vec::new();
                    if let Some(ref query) = self.plugin_query {
                        collect_query_spans(
                            query,
                            tree.root_node(),
                            self.cached_source.as_bytes(),
                            abs_start,
                            abs_end,
                            &mut raw,
                        );
                    }
                    collect_ts_spans(
                        tree.root_node(),
                        self.language,
                        abs_start,
                        abs_end,
                        &mut raw,
                    );
                    fill_span_gaps(window_text.len(), raw)
                } else {
                    vec![HighlightSpan {
                        range: 0..window_text.len(),
                        kind: HighlightKind::Normal,
                    }]
                }
            }
            LanguageId::Markdown => tokenize_markdown_line(window_text),
            LanguageId::Toml => tokenize_toml_line(window_text),
            LanguageId::Json => tokenize_json_line(window_text),
            LanguageId::PlainText => vec![HighlightSpan {
                range: 0..window_text.len(),
                kind: HighlightKind::Normal,
            }],
        };

        (spans, false)
    }
}

fn collect_query_spans(
    query: &Query,
    root: Node<'_>,
    source: &[u8],
    win_start: usize,
    win_end: usize,
    out: &mut Vec<HighlightSpan>,
) {
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(win_start..win_end);
    let capture_names = query.capture_names();
    for (m, cap_idx) in cursor.captures(query, root, source) {
        let cap = m.captures[cap_idx];
        let Some(name) = capture_names.get(cap.index as usize) else {
            continue;
        };
        let Some(kind) = classify_capture_name(name) else {
            continue;
        };
        let node = cap.node;
        if node.end_byte() <= win_start || node.start_byte() >= win_end {
            continue;
        }
        let start = node.start_byte().saturating_sub(win_start);
        let end = node.end_byte().min(win_end).saturating_sub(win_start);
        if end > start {
            out.push(HighlightSpan {
                range: start..end,
                kind,
            });
        }
    }
}

fn classify_capture_name(name: &str) -> Option<HighlightKind> {
    let head = name.split('.').next().unwrap_or(name);
    match head {
        "keyword" => Some(HighlightKind::Keyword),
        "type" | "type_name" => Some(HighlightKind::TypeName),
        "function" | "method" => Some(HighlightKind::Function),
        "string" => Some(HighlightKind::String),
        "comment" => Some(HighlightKind::Comment),
        "number" | "constant" => Some(HighlightKind::Number),
        "macro" => Some(HighlightKind::Macro),
        "operator" => Some(HighlightKind::Operator),
        "heading" | "title" => Some(HighlightKind::Heading),
        _ => None,
    }
}

fn collect_ts_spans(
    node: Node<'_>,
    lang: LanguageId,
    win_start: usize,
    win_end: usize,
    out: &mut Vec<HighlightSpan>,
) {
    if node.end_byte() <= win_start || node.start_byte() >= win_end {
        return;
    }

    if let Some(kind) = classify_ts_node(node, lang)
        && (node.child_count() == 0
            || matches!(
                kind,
                HighlightKind::Comment | HighlightKind::String | HighlightKind::Number
            ))
    {
        let start = node.start_byte().saturating_sub(win_start);
        let end = (node.end_byte().min(win_end)).saturating_sub(win_start);
        if end > start {
            out.push(HighlightSpan {
                range: start..end,
                kind,
            });
            return;
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ts_spans(child, lang, win_start, win_end, out);
    }
}

fn classify_ts_node(node: Node<'_>, lang: LanguageId) -> Option<HighlightKind> {
    let kind = node.kind();
    match kind {
        "line_comment" | "block_comment" | "comment" => return Some(HighlightKind::Comment),
        "string_literal"
        | "raw_string_literal"
        | "char_literal"
        | "interpreted_string_literal"
        | "rune_literal"
        | "string_content" => return Some(HighlightKind::String),
        "integer_literal" | "float_literal" | "int_literal" | "imaginary_literal" => {
            return Some(HighlightKind::Number);
        }
        "type_identifier" | "primitive_type" => return Some(HighlightKind::TypeName),
        "!" if lang == LanguageId::Rust
            && node
                .parent()
                .is_some_and(|p| p.kind() == "macro_invocation") =>
        {
            return Some(HighlightKind::Macro);
        }
        _ => {}
    }

    if let Some(parent) = node.parent() {
        let pk = parent.kind();
        if kind == "identifier" {
            if matches!(
                pk,
                "function_item" | "function_declaration" | "method_declaration"
            ) {
                return Some(HighlightKind::Function);
            }
            if pk == "macro_invocation" {
                return Some(HighlightKind::Macro);
            }
        }
        if kind == "field_identifier" && matches!(pk, "call_expression") {
            return Some(HighlightKind::Function);
        }
    }

    if node.child_count() == 0 && node.is_named() {
        if kind == "boolean_literal" || kind == "true" || kind == "false" || kind == "nil" {
            return Some(HighlightKind::Keyword);
        }
        return None;
    }

    if node.child_count() == 0 && is_keyword_token(kind, lang) {
        return Some(HighlightKind::Keyword);
    }
    None
}

fn is_keyword_token(token: &str, lang: LanguageId) -> bool {
    match lang {
        LanguageId::Rust => matches!(
            token,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "use"
                | "mod"
                | "if"
                | "else"
                | "match"
                | "for"
                | "while"
                | "loop"
                | "return"
                | "break"
                | "continue"
                | "async"
                | "await"
                | "where"
                | "type"
                | "const"
                | "static"
                | "self"
                | "Self"
                | "super"
                | "crate"
                | "ref"
                | "as"
                | "in"
                | "true"
                | "false"
        ),
        LanguageId::Go => matches!(
            token,
            "func"
                | "package"
                | "import"
                | "type"
                | "struct"
                | "interface"
                | "var"
                | "const"
                | "if"
                | "else"
                | "for"
                | "range"
                | "switch"
                | "case"
                | "default"
                | "return"
                | "break"
                | "continue"
                | "go"
                | "defer"
                | "select"
                | "chan"
                | "map"
                | "true"
                | "false"
                | "nil"
        ),
        _ => false,
    }
}

fn fill_span_gaps(total_len: usize, mut spans: Vec<HighlightSpan>) -> Vec<HighlightSpan> {
    spans.sort_by_key(|s| (s.range.start, s.range.end));
    let mut out = Vec::with_capacity(spans.len() + 2);
    let mut cursor = 0usize;
    for s in spans {
        if s.range.end <= cursor {
            continue;
        }
        let start = s.range.start.max(cursor);
        if start > cursor {
            out.push(HighlightSpan {
                range: cursor..start,
                kind: HighlightKind::Normal,
            });
        }
        out.push(HighlightSpan {
            range: start..s.range.end,
            kind: s.kind,
        });
        cursor = s.range.end;
    }
    if cursor < total_len {
        out.push(HighlightSpan {
            range: cursor..total_len,
            kind: HighlightKind::Normal,
        });
    }
    out
}

fn tokenize_markdown_line(line: &str) -> Vec<HighlightSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![HighlightSpan {
            range: 0..line.len(),
            kind: HighlightKind::Heading,
        }];
    }
    if trimmed.starts_with("```") {
        return vec![HighlightSpan {
            range: 0..line.len(),
            kind: HighlightKind::Comment,
        }];
    }
    if trimmed.starts_with('>') {
        return vec![HighlightSpan {
            range: 0..line.len(),
            kind: HighlightKind::String,
        }];
    }
    vec![HighlightSpan {
        range: 0..line.len(),
        kind: HighlightKind::Normal,
    }]
}

fn tokenize_toml_line(line: &str) -> Vec<HighlightSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![HighlightSpan {
            range: 0..line.len(),
            kind: HighlightKind::Comment,
        }];
    }
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        return vec![HighlightSpan {
            range: 0..line.len(),
            kind: HighlightKind::Heading,
        }];
    }
    if let Some(eq) = line.find('=') {
        let mut out = vec![HighlightSpan {
            range: 0..eq,
            kind: HighlightKind::Keyword,
        }];
        out.push(HighlightSpan {
            range: eq..eq + 1,
            kind: HighlightKind::Operator,
        });
        if eq + 1 < line.len() {
            let rhs_kind = if line[eq + 1..].trim_start().starts_with('"') {
                HighlightKind::String
            } else {
                HighlightKind::Normal
            };
            out.push(HighlightSpan {
                range: eq + 1..line.len(),
                kind: rhs_kind,
            });
        }
        return out;
    }
    vec![HighlightSpan {
        range: 0..line.len(),
        kind: HighlightKind::Normal,
    }]
}

fn tokenize_json_line(line: &str) -> Vec<HighlightSpan> {
    if let Some(colon) = line.find(':') {
        let mut out = vec![HighlightSpan {
            range: 0..colon,
            kind: HighlightKind::Keyword,
        }];
        out.push(HighlightSpan {
            range: colon..line.len(),
            kind: HighlightKind::String,
        });
        return out;
    }
    vec![HighlightSpan {
        range: 0..line.len(),
        kind: HighlightKind::Normal,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_query_preserves_previous() {
        let src = "fn demo(value: usize) -> usize { value + 1 }\n";
        let doc = EditorDocument::from_text(src);
        let mut highlighter = SyntaxHighlighter::new(LanguageId::Rust);
        highlighter.sync_document(&doc);

        let line = "fn demo(value: usize) -> usize { value + 1 }";
        let (original_spans, degraded) = highlighter.highlight_line_window(0, line, 0, line.len());
        assert!(!degraded);

        assert!(
            highlighter
                .set_plugin_query(Some("(identifier) @function"))
                .is_ok()
        );
        let (spans_before_error, _) = highlighter.highlight_line_window(0, line, 0, line.len());
        assert_ne!(spans_before_error, original_spans);

        // 非法查询必须报错且原样保留上一次成功编译的规则
        assert!(highlighter.set_plugin_query(Some("(")).is_err());
        let (spans_after_error, _) = highlighter.highlight_line_window(0, line, 0, line.len());
        assert_eq!(spans_after_error, spans_before_error);

        // 停用（None）后恢复原始默认高亮
        assert!(highlighter.set_plugin_query(None).is_ok());
        let (spans_after_disable, _) = highlighter.highlight_line_window(0, line, 0, line.len());
        assert_eq!(spans_after_disable, original_spans);

        // 非 Rust/Go 语言拒绝加载插件高亮查询
        let mut plain = SyntaxHighlighter::new(LanguageId::Markdown);
        assert!(
            plain
                .set_plugin_query(Some("(identifier) @function"))
                .is_err()
        );
    }
}
