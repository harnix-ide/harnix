//! 同源 Markdown 安全解析器与大纲目录提取（FR-A17 / FR-C10–C12）。
//!
//! 对 `<script>` 等危险 HTML 注入做转义清洗，对远程 `http://`/`https://` 图片默认拦截仅显示占位说明。

/// 大纲标题条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownHeading {
    pub level: u8,
    pub title: String,
    pub line: usize,
}

/// 预览块模型（编辑器 Markdown 预览与 Agent 消息流共用此渲染数据结构）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        text: String,
        line: usize,
    },
    CodeBlock {
        lang: String,
        code: String,
    },
    TaskItem {
        checked: bool,
        text: String,
    },
    BulletItem(String),
    Quote(String),
    Paragraph(String),
    ImageBlocked {
        alt: String,
        url: String,
    },
    LocalImage {
        alt: String,
        path: String,
    },
}

/// 完整解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownDocument {
    pub headings: Vec<MarkdownHeading>,
    pub blocks: Vec<MarkdownBlock>,
}

/// 解析 CommonMark/GFM 子集（标题、代码块、任务列表、列表、引用、图片策略与 XSS 消毒）。
pub fn parse_markdown(input: &str) -> MarkdownDocument {
    let mut headings = Vec::new();
    let mut blocks = Vec::new();
    let mut in_code_fence = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();

    for (line_idx, raw_line) in input.lines().enumerate() {
        let line = sanitize_dangerous_html(raw_line);
        let trimmed = line.trim();

        if let Some(rest) = trimmed.strip_prefix("```") {
            if in_code_fence {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang: std::mem::take(&mut code_lang),
                    code: code_buf.trim_end_matches('\n').to_string(),
                });
                code_buf.clear();
                in_code_fence = false;
            } else {
                in_code_fence = true;
                code_lang = rest.trim().to_string();
            }
            continue;
        }

        if in_code_fence {
            code_buf.push_str(&line);
            code_buf.push('\n');
            continue;
        }

        if trimmed.is_empty() {
            continue;
        }

        if let Some((level, title)) = parse_heading_line(trimmed) {
            headings.push(MarkdownHeading {
                level,
                title: title.to_string(),
                line: line_idx,
            });
            blocks.push(MarkdownBlock::Heading {
                level,
                text: title.to_string(),
                line: line_idx,
            });
            continue;
        }

        if let Some(img_block) = parse_image_line(trimmed) {
            blocks.push(img_block);
            continue;
        }

        if let Some(task) = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("* [ ] "))
        {
            blocks.push(MarkdownBlock::TaskItem {
                checked: false,
                text: task.to_string(),
            });
            continue;
        }
        if let Some(task) = trimmed
            .strip_prefix("- [x] ")
            .or_else(|| trimmed.strip_prefix("- [X] "))
            .or_else(|| trimmed.strip_prefix("* [x] "))
        {
            blocks.push(MarkdownBlock::TaskItem {
                checked: true,
                text: task.to_string(),
            });
            continue;
        }

        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            blocks.push(MarkdownBlock::BulletItem(item.to_string()));
            continue;
        }

        if let Some(quote) = trimmed.strip_prefix("> ") {
            blocks.push(MarkdownBlock::Quote(quote.to_string()));
            continue;
        }

        blocks.push(MarkdownBlock::Paragraph(trimmed.to_string()));
    }

    if in_code_fence && !code_buf.is_empty() {
        blocks.push(MarkdownBlock::CodeBlock {
            lang: code_lang,
            code: code_buf.trim_end_matches('\n').to_string(),
        });
    }

    MarkdownDocument { headings, blocks }
}

fn parse_heading_line(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = trimmed.get(hashes..)?;
    let title = rest.strip_prefix(' ')?.trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes as u8, title))
}

fn parse_image_line(trimmed: &str) -> Option<MarkdownBlock> {
    let rest = trimmed.strip_prefix("![")?;
    let close_alt = rest.find("](")?;
    let alt = rest[..close_alt].to_string();
    let after = &rest[close_alt + 2..];
    let close_url = after.find(')')?;
    let target = after[..close_url].trim().to_string();
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(MarkdownBlock::ImageBlocked { alt, url: target })
    } else {
        Some(MarkdownBlock::LocalImage { alt, path: target })
    }
}

/// 对 `<script`、`onerror=` 与 `javascript:` 等脚本注入载体进行无害化转义（FR-C12）。
fn sanitize_dangerous_html(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("<script")
        || lower.contains("</script")
        || lower.contains("javascript:")
        || lower.contains("onerror=")
    {
        line.replace('<', "&lt;").replace('>', "&gt;")
    } else {
        line.to_string()
    }
}
