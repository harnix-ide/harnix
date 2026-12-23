//! 大仓库持久化增量代码与符号索引：离线 Tree-sitter（Rust/Go）+ TS/JS/Python 符号提取、
//! 词袋 BM25 检索与紧凑仓库骨架图。索引存储在 `<state_dir>/code_index.json`，不污染工作区。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

const INDEX_SCHEMA_VERSION: u32 = 1;
const MAX_INDEXED_FILES: usize = 20_000;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_TERMS_PER_FILE: usize = 128;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".venv",
    "venv",
    "__pycache__",
    "vendor",
    ".harnix",
    ".idea",
    ".vscode",
];

/// 单条已索引的代码符号记录（行号 1-based）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedSymbol {
    pub name: String,
    pub kind: String,
    pub start_line: u32,
    pub end_line: u32,
    #[serde(default)]
    pub container: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub is_pub: bool,
}

/// 单个文件的持久化索引条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexedFileEntry {
    language: String,
    size_bytes: u64,
    mtime_ms: u64,
    symbols: Vec<IndexedSymbol>,
    #[serde(default)]
    imports: Vec<String>,
    #[serde(default)]
    term_freq: BTreeMap<String, u32>,
    #[serde(default)]
    token_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCodeIndex {
    version: u32,
    workspace_root: String,
    updated_ms: u64,
    files: BTreeMap<String, IndexedFileEntry>,
}

impl PersistedCodeIndex {
    fn empty(workspace_root: &Path) -> Self {
        Self {
            version: INDEX_SCHEMA_VERSION,
            workspace_root: workspace_root.display().to_string(),
            updated_ms: 0,
            files: BTreeMap::new(),
        }
    }
}

/// 增量索引刷新统计。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeIndexStats {
    pub indexed_files: usize,
    pub total_symbols: usize,
    pub reused_files: usize,
    pub reindexed_files: usize,
    pub removed_files: usize,
    pub elapsed_ms: u64,
    pub languages: BTreeMap<String, usize>,
}

/// 符号检索命中条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolSearchHit {
    pub file: String,
    pub name: String,
    pub kind: String,
    pub start_line: u32,
    pub end_line: u32,
    pub container: String,
    pub signature: String,
    pub is_pub: bool,
    pub score: u32,
}

/// BM25 风格代码检索命中条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeSearchHit {
    pub file: String,
    pub language: String,
    pub score: f32,
    pub matched_symbols: Vec<String>,
    pub matched_lines: Vec<String>,
}

/// 工作区级持久化增量代码与符号索引管理器。
pub struct CodeIndexManager {
    workspace_canon: PathBuf,
    index_path: PathBuf,
    state: Mutex<IndexRuntimeState>,
}

struct IndexRuntimeState {
    loaded: bool,
    data: PersistedCodeIndex,
}

impl CodeIndexManager {
    /// 打开或加载已有的磁盘索引缓存（损坏或版本不匹配时自动回退为空索引，按需重建）。
    pub fn open(workspace_canon: PathBuf, state_dir: PathBuf) -> Self {
        let index_path = state_dir.join("code_index.json");
        let loaded_data = load_persisted_index(&index_path, &workspace_canon);
        let (loaded, data) = match loaded_data {
            Some(idx) => (true, idx),
            None => (false, PersistedCodeIndex::empty(&workspace_canon)),
        };
        Self {
            workspace_canon,
            index_path,
            state: Mutex::new(IndexRuntimeState { loaded, data }),
        }
    }

    pub fn index_path(&self) -> &Path {
        &self.index_path
    }

    /// 返回简洁的单行索引状态摘要；尚未建立索引时返回空字符串。
    pub fn summary_line(&self) -> String {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.loaded || guard.data.files.is_empty() {
            return String::new();
        }
        let files = guard.data.files.len();
        let syms: usize = guard.data.files.values().map(|f| f.symbols.len()).sum();
        format!("已索引 {files} 文件 · {syms} 符号")
    }

    /// 执行增量扫描与符号提取；仅在有文件新增、修改、删除或 `force=true` 时原子写盘。
    pub fn refresh_incremental(&self, force: bool) -> Result<CodeIndexStats, String> {
        let started = Instant::now();
        let mut disk_files: Vec<(String, PathBuf, u64, u64)> = Vec::new();
        collect_indexable_files(
            &self.workspace_canon,
            &self.workspace_canon,
            &mut disk_files,
        );
        disk_files.sort_by(|a, b| a.0.cmp(&b.0));

        let existing = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if force {
                BTreeMap::new()
            } else {
                guard.data.files.clone()
            }
        };

        let mut next_files: BTreeMap<String, IndexedFileEntry> = BTreeMap::new();
        let mut seen: HashSet<String> = HashSet::with_capacity(disk_files.len());
        let mut reused_files = 0usize;
        let mut reindexed_files = 0usize;

        for (rel, full_path, size_bytes, mtime_ms) in disk_files {
            seen.insert(rel.clone());
            if !force
                && let Some(prev) = existing.get(&rel)
                && prev.size_bytes == size_bytes
                && prev.mtime_ms == mtime_ms
            {
                next_files.insert(rel, prev.clone());
                reused_files += 1;
                continue;
            }
            let Ok(bytes) = fs::read(&full_path) else {
                continue;
            };
            if bytes.contains(&0) {
                continue;
            }
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            let entry = index_single_file(&rel, &text, size_bytes, mtime_ms);
            next_files.insert(rel, entry);
            reindexed_files += 1;
        }

        let removed_files = if force {
            0
        } else {
            existing.keys().filter(|k| !seen.contains(*k)).count()
        };

        let changed = force || reindexed_files > 0 || removed_files > 0;
        let mut languages: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_symbols = 0usize;
        for f in next_files.values() {
            total_symbols += f.symbols.len();
            *languages.entry(f.language.clone()).or_insert(0) += 1;
        }
        let indexed_files = next_files.len();

        let should_persist = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let first_load = !guard.loaded;
            guard.loaded = true;
            if changed || first_load {
                guard.data = PersistedCodeIndex {
                    version: INDEX_SCHEMA_VERSION,
                    workspace_root: self.workspace_canon.display().to_string(),
                    updated_ms: now_ms(),
                    files: next_files,
                };
                true
            } else {
                false
            }
        };

        if should_persist {
            let snapshot = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.data.clone()
            };
            save_persisted_index(&self.index_path, &snapshot)?;
        }

        Ok(CodeIndexStats {
            indexed_files,
            total_symbols,
            reused_files,
            reindexed_files,
            removed_files,
            elapsed_ms: started.elapsed().as_millis() as u64,
            languages,
        })
    }

    /// 跨工作区检索符号（精确 > 前缀 > 分词 > 子串排序），自动按需增量刷新。
    pub fn query_symbols(
        &self,
        query: &str,
        kind_filter: Option<&str>,
        path_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SymbolSearchHit>, String> {
        self.refresh_incremental(false)?;
        let q = query.trim().to_ascii_lowercase();
        let q_tokens = tokenize_identifier(&q);
        let kind_norm = kind_filter
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty());
        let prefix = normalize_prefix(path_prefix);
        let limit = limit.clamp(1, 100);

        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut hits = Vec::new();
        for (file, entry) in &guard.data.files {
            if let Some(pref) = prefix.as_deref()
                && !file_matches_prefix(file, pref)
            {
                continue;
            }
            for sym in &entry.symbols {
                if let Some(kf) = kind_norm.as_deref()
                    && sym.kind.to_ascii_lowercase() != kf
                {
                    continue;
                }
                let score = score_symbol(&q, &q_tokens, sym);
                if score == 0 {
                    continue;
                }
                hits.push(SymbolSearchHit {
                    file: file.clone(),
                    name: sym.name.clone(),
                    kind: sym.kind.clone(),
                    start_line: sym.start_line,
                    end_line: sym.end_line,
                    container: sym.container.clone(),
                    signature: sym.signature.clone(),
                    is_pub: sym.is_pub,
                    score,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.start_line.cmp(&b.start_line))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    /// BM25 风格代码检索：基于路径、符号名和文件标识符词频打分，只读取 Top 候选文件抽取行摘录。
    pub fn search_code(
        &self,
        query: &str,
        path_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CodeSearchHit>, String> {
        let q_tokens = tokenize_identifier(query);
        if q_tokens.is_empty() {
            return Err("search 模式需要提供非空 query".to_string());
        }
        self.refresh_incremental(false)?;
        let prefix = normalize_prefix(path_prefix);
        let limit = limit.clamp(1, 50);

        let scored_files: Vec<(String, String, f32, Vec<String>)> = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let doc_count = guard.data.files.len().max(1) as f32;
            let avg_len = {
                let total: u64 = guard
                    .data
                    .files
                    .values()
                    .map(|f| f.token_count as u64)
                    .sum();
                (total as f32 / doc_count).max(1.0)
            };

            let mut df: HashMap<String, usize> = HashMap::new();
            for tok in &q_tokens {
                let c = guard
                    .data
                    .files
                    .iter()
                    .filter(|(p, f)| {
                        f.term_freq.contains_key(tok) || p.to_ascii_lowercase().contains(tok)
                    })
                    .count();
                df.insert(tok.clone(), c);
            }

            let k1 = 1.2_f32;
            let b = 0.75_f32;
            let mut results = Vec::new();
            for (file, entry) in &guard.data.files {
                if let Some(pref) = prefix.as_deref()
                    && !file_matches_prefix(file, pref)
                {
                    continue;
                }
                let file_lower = file.to_ascii_lowercase();
                let dl = (entry.token_count as f32).max(1.0);
                let mut score = 0.0_f32;
                for tok in &q_tokens {
                    let tf = *entry.term_freq.get(tok).unwrap_or(&0) as f32;
                    let df_v = *df.get(tok).unwrap_or(&0) as f32;
                    let idf = ((doc_count - df_v + 0.5) / (df_v + 0.5) + 1.0).ln();
                    if tf > 0.0 {
                        score +=
                            idf * ((tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avg_len)));
                    }
                    if file_lower.contains(tok) {
                        score += 2.0 * idf.max(0.5);
                    }
                }
                let mut matched_symbols = Vec::new();
                for sym in &entry.symbols {
                    let sym_lower = sym.name.to_ascii_lowercase();
                    if q_tokens.iter().any(|tok| sym_lower.contains(tok)) {
                        score += if sym.is_pub { 1.8 } else { 1.2 };
                        if matched_symbols.len() < 5 {
                            matched_symbols.push(format!("{} (L{})", sym.name, sym.start_line));
                        }
                    }
                }
                if score > 0.0 {
                    results.push((file.clone(), entry.language.clone(), score, matched_symbols));
                }
            }
            results.sort_by(|a, b| {
                b.2.partial_cmp(&a.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });
            results.truncate(limit);
            results
        };

        let mut hits = Vec::with_capacity(scored_files.len());
        for (file, language, score, matched_symbols) in scored_files {
            let full = self.workspace_canon.join(&file);
            let matched_lines = extract_matching_lines(&full, &q_tokens, 3);
            hits.push(CodeSearchHit {
                file,
                language,
                score,
                matched_symbols,
                matched_lines,
            });
        }
        Ok(hits)
    }

    /// 输出紧凑仓库骨架图：按跨文件导入引用入度 + 公开符号数排序。
    pub fn repo_map(
        &self,
        path_prefix: Option<&str>,
        max_files: usize,
        max_symbols_per_file: usize,
    ) -> Result<String, String> {
        self.refresh_incremental(false)?;
        let prefix = normalize_prefix(path_prefix);
        let max_files = max_files.clamp(1, 80);
        let max_symbols_per_file = max_symbols_per_file.clamp(1, 20);

        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut import_mentions: HashMap<String, usize> = HashMap::new();
        for entry in guard.data.files.values() {
            for imp in &entry.imports {
                for tok in tokenize_identifier(imp) {
                    if tok.len() >= 3 {
                        *import_mentions.entry(tok).or_insert(0) += 1;
                    }
                }
            }
        }

        let mut ranked: Vec<(&str, &IndexedFileEntry, usize)> = Vec::new();
        for (file, entry) in &guard.data.files {
            if let Some(pref) = prefix.as_deref()
                && !file_matches_prefix(file, pref)
            {
                continue;
            }
            if entry.symbols.is_empty() {
                continue;
            }
            let stem = Path::new(file)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let inbound = import_mentions.get(&stem).copied().unwrap_or(0);
            let pub_count = entry.symbols.iter().filter(|s| s.is_pub).count();
            let weight = inbound * 3 + pub_count * 2 + entry.symbols.len();
            ranked.push((file.as_str(), entry, weight));
        }

        ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
        ranked.truncate(max_files);

        if ranked.is_empty() {
            return Ok("当前范围内未索引到符号。".to_string());
        }

        let total_files = guard.data.files.len();
        let total_symbols: usize = guard.data.files.values().map(|f| f.symbols.len()).sum();
        let mut out = format!(
            "仓库骨架（总计 {total_files} 文件 / {total_symbols} 符号，展示 Top {} 文件）\n",
            ranked.len()
        );
        for (file, entry, _) in ranked {
            out.push_str(&format!("\n{file} ({})\n", entry.language));
            let mut syms: Vec<&IndexedSymbol> = entry.symbols.iter().collect();
            syms.sort_by(|a, b| {
                b.is_pub
                    .cmp(&a.is_pub)
                    .then_with(|| a.start_line.cmp(&b.start_line))
            });
            for sym in syms.into_iter().take(max_symbols_per_file) {
                let vis = if sym.is_pub { "pub " } else { "" };
                let scope = if sym.container.is_empty() {
                    String::new()
                } else {
                    format!("{}::", sym.container)
                };
                out.push_str(&format!(
                    "  - {vis}[{}] {scope}{} (L{}-L{})\n",
                    sym.kind, sym.name, sym.start_line, sym.end_line
                ));
            }
        }
        Ok(out)
    }
}

fn load_persisted_index(path: &Path, workspace_canon: &Path) -> Option<PersistedCodeIndex> {
    let raw = fs::read_to_string(path).ok()?;
    let idx: PersistedCodeIndex = serde_json::from_str(&raw).ok()?;
    if idx.version != INDEX_SCHEMA_VERSION {
        return None;
    }
    if idx.workspace_root != workspace_canon.display().to_string() {
        return None;
    }
    Some(idx)
}

fn save_persisted_index(path: &Path, idx: &PersistedCodeIndex) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建索引目录失败: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_vec(idx).map_err(|e| format!("序列化索引失败: {e}"))?;
    fs::write(&tmp, body).map_err(|e| format!("写入临时索引文件失败: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("替换索引文件失败: {e}"))?;
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn collect_indexable_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf, u64, u64)>) {
    if out.len() >= MAX_INDEXED_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_INDEXED_FILES {
            return;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if SKIP_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            collect_indexable_files(root, &path, out);
            continue;
        }
        if !ft.is_file() || !is_indexable_extension(&path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let size = meta.len();
        if size > MAX_FILE_BYTES {
            continue;
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        out.push((rel_str, path, size, mtime_ms));
    }
}

fn detect_language(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "go" => "go",
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" | "pyi" => "python",
        "toml" => "toml",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "proto" => "proto",
        "sql" => "sql",
        "sh" => "shell",
        _ => "text",
    }
}

fn is_indexable_extension(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "rs" | "go"
            | "ts"
            | "tsx"
            | "mts"
            | "cts"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "py"
            | "pyi"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "md"
            | "proto"
            | "sql"
            | "sh"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "java"
            | "kt"
            | "swift"
            | "css"
            | "html"
    )
}

fn index_single_file(
    rel_path: &str,
    text: &str,
    size_bytes: u64,
    mtime_ms: u64,
) -> IndexedFileEntry {
    let language = detect_language(rel_path).to_string();
    let (symbols, imports) = match language.as_str() {
        "rust" => extract_rust_symbols_and_imports(text),
        "go" => extract_go_symbols_and_imports(text),
        "typescript" | "javascript" => extract_ts_js_symbols_and_imports(text),
        "python" => extract_python_symbols_and_imports(text),
        _ => (Vec::new(), Vec::new()),
    };
    let (term_freq, token_count) = build_term_freq(text);
    IndexedFileEntry {
        language,
        size_bytes,
        mtime_ms,
        symbols,
        imports,
        term_freq,
        token_count,
    }
}

fn extract_rust_symbols_and_imports(text: &str) -> (Vec<IndexedSymbol>, Vec<String>) {
    let mut parser = Parser::new();
    if parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .is_err()
    {
        return (Vec::new(), Vec::new());
    }
    let Some(tree) = parser.parse(text, None) else {
        return (Vec::new(), Vec::new());
    };
    let src = text.as_bytes();
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    walk_rust_node(tree.root_node(), src, "", &mut symbols, &mut imports);
    (symbols, imports)
}

fn walk_rust_node(
    node: Node<'_>,
    src: &[u8],
    container: &str,
    symbols: &mut Vec<IndexedSymbol>,
    imports: &mut Vec<String>,
) {
    let kind = node.kind();
    match kind {
        "use_declaration" => {
            if let Ok(t) = node.utf8_text(src) {
                imports.push(compact_single_line(t, 120));
            }
            return;
        }
        "impl_item" => {
            let impl_name = node
                .child_by_field_name("type")
                .and_then(|n| n.utf8_text(src).ok())
                .map(|s| compact_single_line(s, 64))
                .unwrap_or_default();
            let mut cursor = node.walk();
            if let Some(body) = node.child_by_field_name("body") {
                let mut bc = body.walk();
                for child in body.children(&mut bc) {
                    walk_rust_node(child, src, &impl_name, symbols, imports);
                }
            } else {
                for child in node.children(&mut cursor) {
                    walk_rust_node(child, src, &impl_name, symbols, imports);
                }
            }
            return;
        }
        "function_item" | "struct_item" | "enum_item" | "trait_item" | "type_item"
        | "const_item" | "static_item" | "mod_item" | "macro_definition" => {
            let sym_kind = match kind {
                "function_item" => {
                    if container.is_empty() {
                        "fn"
                    } else {
                        "method"
                    }
                }
                "struct_item" => "struct",
                "enum_item" => "enum",
                "trait_item" => "trait",
                "type_item" => "type",
                "const_item" => "const",
                "static_item" => "static",
                "mod_item" => "mod",
                _ => "macro",
            };
            if let Some(name_node) = node.child_by_field_name("name")
                && let Ok(name) = name_node.utf8_text(src)
            {
                let raw_text = node.utf8_text(src).unwrap_or("");
                let is_pub = raw_text.trim_start().starts_with("pub ");
                let sig = first_signature_line(raw_text);
                symbols.push(IndexedSymbol {
                    name: name.to_string(),
                    kind: sym_kind.to_string(),
                    start_line: node.start_position().row as u32 + 1,
                    end_line: node.end_position().row as u32 + 1,
                    container: container.to_string(),
                    signature: sig,
                    is_pub,
                });
            }
            if kind == "mod_item"
                && let Some(body) = node.child_by_field_name("body")
            {
                let mod_name = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("");
                let next_container = if container.is_empty() {
                    mod_name.to_string()
                } else {
                    format!("{container}::{mod_name}")
                };
                let mut bc = body.walk();
                for child in body.children(&mut bc) {
                    walk_rust_node(child, src, &next_container, symbols, imports);
                }
            }
            return;
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_rust_node(child, src, container, symbols, imports);
    }
}

fn extract_go_symbols_and_imports(text: &str) -> (Vec<IndexedSymbol>, Vec<String>) {
    let mut parser = Parser::new();
    if parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .is_err()
    {
        return (Vec::new(), Vec::new());
    }
    let Some(tree) = parser.parse(text, None) else {
        return (Vec::new(), Vec::new());
    };
    let src = text.as_bytes();
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    walk_go_node(tree.root_node(), src, &mut symbols, &mut imports);
    (symbols, imports)
}

fn walk_go_node(
    node: Node<'_>,
    src: &[u8],
    symbols: &mut Vec<IndexedSymbol>,
    imports: &mut Vec<String>,
) {
    match node.kind() {
        "import_spec" => {
            if let Ok(t) = node.utf8_text(src) {
                imports.push(compact_single_line(t, 120));
            }
            return;
        }
        "function_declaration" => {
            if let Some(name_node) = node.child_by_field_name("name")
                && let Ok(name) = name_node.utf8_text(src)
            {
                let raw = node.utf8_text(src).unwrap_or("");
                symbols.push(IndexedSymbol {
                    name: name.to_string(),
                    kind: "fn".to_string(),
                    start_line: node.start_position().row as u32 + 1,
                    end_line: node.end_position().row as u32 + 1,
                    container: String::new(),
                    signature: first_signature_line(raw),
                    is_pub: is_go_exported(name),
                });
            }
            return;
        }
        "method_declaration" => {
            if let Some(name_node) = node.child_by_field_name("name")
                && let Ok(name) = name_node.utf8_text(src)
            {
                let receiver = node
                    .child_by_field_name("receiver")
                    .and_then(|n| n.utf8_text(src).ok())
                    .map(|s| compact_single_line(s, 48))
                    .unwrap_or_default();
                let raw = node.utf8_text(src).unwrap_or("");
                symbols.push(IndexedSymbol {
                    name: name.to_string(),
                    kind: "method".to_string(),
                    start_line: node.start_position().row as u32 + 1,
                    end_line: node.end_position().row as u32 + 1,
                    container: receiver,
                    signature: first_signature_line(raw),
                    is_pub: is_go_exported(name),
                });
            }
            return;
        }
        "type_spec" => {
            if let Some(name_node) = node.child_by_field_name("name")
                && let Ok(name) = name_node.utf8_text(src)
            {
                let raw = node.utf8_text(src).unwrap_or("");
                let sym_kind = if raw.contains("struct") {
                    "struct"
                } else if raw.contains("interface") {
                    "interface"
                } else {
                    "type"
                };
                symbols.push(IndexedSymbol {
                    name: name.to_string(),
                    kind: sym_kind.to_string(),
                    start_line: node.start_position().row as u32 + 1,
                    end_line: node.end_position().row as u32 + 1,
                    container: String::new(),
                    signature: first_signature_line(raw),
                    is_pub: is_go_exported(name),
                });
            }
            return;
        }
        "const_spec" | "var_spec" => {
            let sym_kind = if node.kind() == "const_spec" {
                "const"
            } else {
                "var"
            };
            if let Some(name_node) = node.child_by_field_name("name")
                && let Ok(name) = name_node.utf8_text(src)
            {
                let raw = node.utf8_text(src).unwrap_or("");
                symbols.push(IndexedSymbol {
                    name: name.to_string(),
                    kind: sym_kind.to_string(),
                    start_line: node.start_position().row as u32 + 1,
                    end_line: node.end_position().row as u32 + 1,
                    container: String::new(),
                    signature: first_signature_line(raw),
                    is_pub: is_go_exported(name),
                });
            }
            return;
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_go_node(child, src, symbols, imports);
    }
}

fn is_go_exported(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

fn extract_ts_js_symbols_and_imports(text: &str) -> (Vec<IndexedSymbol>, Vec<String>) {
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.starts_with("import ") && trimmed.contains("from ") {
            imports.push(compact_single_line(trimmed, 120));
            continue;
        }
        let (is_pub, rest) = if let Some(r) = trimmed.strip_prefix("export ") {
            let r = r.strip_prefix("default ").unwrap_or(r);
            let r = r.strip_prefix("async ").unwrap_or(r);
            (true, r)
        } else {
            let r = trimmed.strip_prefix("async ").unwrap_or(trimmed);
            (false, r)
        };
        let parsed = if let Some(r) = rest.strip_prefix("function ") {
            extract_leading_ident(r).map(|n| ("fn", n))
        } else if let Some(r) = rest.strip_prefix("class ") {
            extract_leading_ident(r).map(|n| ("class", n))
        } else if let Some(r) = rest.strip_prefix("interface ") {
            extract_leading_ident(r).map(|n| ("interface", n))
        } else if let Some(r) = rest.strip_prefix("type ") {
            extract_leading_ident(r).map(|n| ("type", n))
        } else if let Some(r) = rest.strip_prefix("enum ") {
            extract_leading_ident(r).map(|n| ("enum", n))
        } else if let Some(r) = rest.strip_prefix("const ")
            && (line.starts_with("export const ") || line.starts_with("const "))
            && rest.contains("=>")
        {
            extract_leading_ident(r).map(|n| ("fn", n))
        } else {
            None
        };
        if let Some((kind, name)) = parsed {
            symbols.push(IndexedSymbol {
                name,
                kind: kind.to_string(),
                start_line: line_no,
                end_line: line_no,
                container: String::new(),
                signature: compact_single_line(trimmed, 120),
                is_pub,
            });
        }
    }
    (symbols, imports)
}

fn extract_python_symbols_and_imports(text: &str) -> (Vec<IndexedSymbol>, Vec<String>) {
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    let mut class_stack: Vec<(usize, String)> = Vec::new();

    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if trimmed.starts_with("import ") || trimmed.starts_with("from ") {
            imports.push(compact_single_line(trimmed, 120));
            continue;
        }
        while let Some((cls_indent, _)) = class_stack.last() {
            if indent <= *cls_indent {
                class_stack.pop();
            } else {
                break;
            }
        }
        if let Some(r) = trimmed.strip_prefix("class ")
            && let Some(name) = extract_leading_ident(r)
        {
            symbols.push(IndexedSymbol {
                name: name.clone(),
                kind: "class".to_string(),
                start_line: line_no,
                end_line: line_no,
                container: String::new(),
                signature: compact_single_line(trimmed, 120),
                is_pub: !name.starts_with('_'),
            });
            class_stack.push((indent, name));
        } else if let Some(r) = trimmed
            .strip_prefix("async def ")
            .or_else(|| trimmed.strip_prefix("def "))
            && let Some(name) = extract_leading_ident(r)
        {
            let container = class_stack
                .last()
                .map(|(_, c)| c.clone())
                .unwrap_or_default();
            let kind = if container.is_empty() { "fn" } else { "method" };
            symbols.push(IndexedSymbol {
                name: name.clone(),
                kind: kind.to_string(),
                start_line: line_no,
                end_line: line_no,
                container,
                signature: compact_single_line(trimmed, 120),
                is_pub: !name.starts_with('_'),
            });
        }
    }
    (symbols, imports)
}

fn extract_leading_ident(s: &str) -> Option<String> {
    let trimmed = s.trim_start().trim_start_matches('*');
    let mut end = 0usize;
    for (i, ch) in trimmed.char_indices() {
        if i == 0 && !(ch.is_ascii_alphabetic() || ch == '_' || ch == '$') {
            return None;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
            end = i + ch.len_utf8();
        } else {
            break;
        }
    }
    (end > 0).then(|| trimmed[..end].to_string())
}

fn first_signature_line(raw: &str) -> String {
    let line = raw.lines().next().unwrap_or(raw);
    let clean = line.split('{').next().unwrap_or(line);
    compact_single_line(clean, 120)
}

fn compact_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn build_term_freq(text: &str) -> (BTreeMap<String, u32>, u32) {
    let mut counts: HashMap<String, u32> = HashMap::new();
    let mut total = 0u32;
    for tok in tokenize_identifier(text) {
        total = total.saturating_add(1);
        *counts.entry(tok).or_insert(0) += 1;
    }
    let mut pairs: Vec<(String, u32)> = counts.into_iter().collect();
    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    pairs.truncate(MAX_TERMS_PER_FILE);
    (pairs.into_iter().collect(), total)
}

/// 按非字母数字、snake_case 与 camelCase 边界切词并转小写。
fn tokenize_identifier(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            let is_upper = ch.is_ascii_uppercase();
            if is_upper && prev_lower && current.len() >= 2 {
                tokens.push(std::mem::take(&mut current));
            }
            current.push(ch.to_ascii_lowercase());
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        } else {
            if current.len() >= 2 {
                tokens.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            prev_lower = false;
        }
    }
    if current.len() >= 2 {
        tokens.push(current);
    }
    tokens
}

fn score_symbol(q_lower: &str, q_tokens: &[String], sym: &IndexedSymbol) -> u32 {
    if q_lower.is_empty() {
        return if sym.is_pub { 2 } else { 1 };
    }
    let name_lower = sym.name.to_ascii_lowercase();
    let base = if name_lower == q_lower {
        100
    } else if name_lower.starts_with(q_lower) {
        70
    } else if name_lower.contains(q_lower) {
        45
    } else {
        let sym_tokens = tokenize_identifier(&sym.name);
        let matched = q_tokens
            .iter()
            .filter(|qt| sym_tokens.iter().any(|st| st == *qt || st.starts_with(*qt)))
            .count();
        if matched == 0 {
            return 0;
        }
        (matched as u32) * 18
    };
    base + if sym.is_pub { 5 } else { 0 }
}

fn normalize_prefix(raw: Option<&str>) -> Option<String> {
    raw.map(|s| {
        s.trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string()
    })
    .filter(|s| !s.is_empty())
}

fn file_matches_prefix(file: &str, prefix: &str) -> bool {
    file == prefix
        || file
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn extract_matching_lines(path: &Path, q_tokens: &[String], max_lines: usize) -> Vec<String> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let lower = line.to_ascii_lowercase();
        if q_tokens.iter().any(|tok| lower.contains(tok)) {
            lines.push(format!("L{}: {}", idx + 1, compact_single_line(line, 120)));
            if lines.len() >= max_lines {
                break;
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("harnix-idx-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn incremental_multilang_index_persists_reuses_updates_and_ranks() {
        let root = temp_dir("multilang");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(ws.join("web")).unwrap();
        fs::create_dir_all(ws.join("py")).unwrap();
        fs::create_dir_all(ws.join("node_modules/pkg")).unwrap();

        fs::write(
            ws.join("src/lib.rs"),
            r#"
use crate::helper::compute_checksum;

pub struct IndexEngine {
    count: usize,
}

impl IndexEngine {
    pub fn build_repo_map(&self) -> String {
        compute_checksum("ok")
    }
}

pub fn helper_entry() {}
"#,
        )
        .unwrap();
        fs::write(
            ws.join("src/service.go"),
            r#"
package svc

import "fmt"

type TokenCache struct{}

func (c *TokenCache) WarmUp() {
    fmt.Println("warm")
}

func ParseHeader(raw string) string {
    return raw
}
"#,
        )
        .unwrap();
        fs::write(
            ws.join("web/app.ts"),
            r#"
import { loadData } from "./api";

export interface UserProfile {
  name: string;
}

export const renderDashboard = () => loadData();
export function startApp() {}
"#,
        )
        .unwrap();
        fs::write(
            ws.join("py/worker.py"),
            r#"
import json

class BatchWorker:
    def run_job(self):
        return json.dumps({})

def _internal_helper():
    pass
"#,
        )
        .unwrap();
        // 被跳过目录
        fs::write(
            ws.join("node_modules/pkg/skip.js"),
            "export function shouldSkip() {}",
        )
        .unwrap();

        let ws_canon = ws.canonicalize().unwrap();
        let mgr = CodeIndexManager::open(ws_canon.clone(), state.clone());
        let first = mgr.refresh_incremental(false).unwrap();
        assert_eq!(first.indexed_files, 4);
        assert_eq!(first.reindexed_files, 4);
        assert_eq!(first.reused_files, 0);
        assert!(first.total_symbols >= 9);
        assert!(mgr.index_path().is_file());
        assert!(mgr.summary_line().contains("已索引 4 文件"));

        // 二次打开应直接命中磁盘缓存，零重解析
        let mgr2 = CodeIndexManager::open(ws_canon.clone(), state.clone());
        let second = mgr2.refresh_incremental(false).unwrap();
        assert_eq!(second.reused_files, 4);
        assert_eq!(second.reindexed_files, 0);
        assert_eq!(second.removed_files, 0);

        // 符号检索：精确 > 前缀 > 子串
        let syms = mgr2
            .query_symbols("build_repo_map", None, None, 10)
            .unwrap();
        assert!(!syms.is_empty());
        assert_eq!(syms[0].name, "build_repo_map");
        assert_eq!(syms[0].kind, "method");
        assert_eq!(syms[0].container, "IndexEngine");
        assert!(syms[0].is_pub);

        let go_syms = mgr2
            .query_symbols("WarmUp", Some("method"), Some("src"), 10)
            .unwrap();
        assert_eq!(go_syms.len(), 1);
        assert_eq!(go_syms[0].file, "src/service.go");

        let ts_syms = mgr2.query_symbols("UserProfile", None, None, 10).unwrap();
        assert_eq!(ts_syms[0].kind, "interface");

        let py_syms = mgr2.query_symbols("run_job", None, None, 10).unwrap();
        assert_eq!(py_syms[0].container, "BatchWorker");

        // BM25 检索与仓库骨架
        let hits = mgr2.search_code("checksum repo map", None, 5).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].file, "src/lib.rs");
        let map = mgr2.repo_map(None, 10, 10).unwrap();
        assert!(map.contains("IndexEngine"));
        assert!(map.contains("TokenCache"));
        assert!(!map.contains("shouldSkip"));

        // 修改 1 个文件并删除 1 个文件，仅增量重索引变动项
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(ws.join("src/lib.rs"), "pub fn renamed_entry_symbol() {}\n").unwrap();
        fs::remove_file(ws.join("py/worker.py")).unwrap();

        let third = mgr2.refresh_incremental(false).unwrap();
        assert_eq!(third.indexed_files, 3);
        assert_eq!(third.reindexed_files, 1);
        assert_eq!(third.reused_files, 2);
        assert_eq!(third.removed_files, 1);
        assert!(
            mgr2.query_symbols("renamed_entry_symbol", None, None, 5)
                .unwrap()
                .iter()
                .any(|s| s.file == "src/lib.rs")
        );
        assert!(
            mgr2.query_symbols("BatchWorker", None, None, 5)
                .unwrap()
                .is_empty()
        );

        let _ = fs::remove_dir_all(root);
    }
}
