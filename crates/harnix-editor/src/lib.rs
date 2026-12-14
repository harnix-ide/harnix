//! Harnix 编辑器核心：文档模型、共用 `DocumentBackend`、多光标、增量语法高亮、Markdown 安全解析与视口缓存。
//!
//! 公共接口只使用自有类型，不向调用方暴露 `crop` 或 `tree-sitter` 类型（FR-C14）。

pub mod backend;
pub mod document;
pub mod highlight;
pub mod markdown;
pub mod viewport;

pub use backend::{
    DocumentBackend, ExternalChangeState, LineEnding, LoadedMeta, LocalDiskBackend, OpenError,
    OpenPayload, SaveError, TextEncoding, compute_sha256_hex,
};
pub use document::{CursorSet, EditorDocument};
pub use highlight::{HighlightKind, HighlightSpan, LanguageId, SyntaxHighlighter};
pub use markdown::{MarkdownBlock, MarkdownDocument, MarkdownHeading, parse_markdown};
pub use viewport::{TextDirection, ViewportCache, VisibleLine};
