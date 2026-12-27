//! 大仓库持久化增量代码与符号索引：离线 Tree-sitter（Rust/Go）+ TS/JS/Python 符号提取、
//! 词袋 BM25 检索与紧凑仓库骨架图。索引存储在 `<state_dir>/code_index.json`，不污染工作区。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

const INDEX_SCHEMA_VERSION: u32 = 2;
const MAX_INDEXED_FILES: usize = 20_000;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_TERMS_PER_FILE: usize = 512;
const REFRESH_TTL_MS: u64 = 2_000;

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
    #[serde(default)]
    hit_file_limit: bool,
    #[serde(default)]
    skipped_oversized_files: usize,
    files: BTreeMap<String, IndexedFileEntry>,
}

impl PersistedCodeIndex {
    fn empty(workspace_root: &Path) -> Self {
        Self {
            version: INDEX_SCHEMA_VERSION,
            workspace_root: workspace_root.display().to_string(),
            updated_ms: 0,
            hit_file_limit: false,
            skipped_oversized_files: 0,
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
    pub hit_file_limit: bool,
    pub skipped_oversized_files: usize,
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
    refresh_lock: Mutex<()>,
    persist_lock: Arc<Mutex<()>>,
    persist_gen: Arc<AtomicU64>,
    state: Mutex<IndexRuntimeState>,
}

type RankedFile = (String, String, f32, Vec<String>);

struct CachedRanking {
    tokens: Vec<String>,
    prefix: Option<String>,
    hybrid: bool,
    results: Vec<RankedFile>,
}

/// 内存倒排与零分配 3-gram 语义索引（不写盘，随 `data.files` 变更懒重建，支撑万级文件毫秒级首次检索）。
struct SearchInvertedIndex {
    files: Vec<String>,
    languages: Vec<String>,
    token_counts: Vec<u32>,
    avg_len: f32,
    /// `term -> [(doc_id, tf)]`
    term_postings: HashMap<String, Vec<(u32, u32)>>,
    /// `path_token -> [doc_id]`
    path_token_postings: HashMap<String, Vec<u32>>,
    /// `symbol_token -> [(doc_id, sym_idx)]`
    symbol_token_postings: HashMap<String, Vec<(u32, u32)>>,
    /// `cluster_idx -> [(doc_id, weight)]`
    concept_postings: Vec<Vec<(u32, f32)>>,
    /// ASCII 3-gram（3 字节定长零分配键）-> `[(doc_id, weight)]`
    trigram_postings: HashMap<[u8; 3], Vec<(u32, f32)>>,
    /// 每个文档语义向量的 L2 范数（用于免全表扫描的精确余弦相似度）
    doc_sem_norms: Vec<f32>,
}

impl SearchInvertedIndex {
    fn build(files_map: &BTreeMap<String, IndexedFileEntry>) -> Self {
        let n = files_map.len();
        let mut files = Vec::with_capacity(n);
        let mut languages = Vec::with_capacity(n);
        let mut token_counts = Vec::with_capacity(n);
        let mut total_tokens: u64 = 0;

        let mut term_postings: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
        let mut path_token_postings: HashMap<String, Vec<u32>> = HashMap::new();
        let mut symbol_token_postings: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
        let mut concept_postings: Vec<Vec<(u32, f32)>> = vec![Vec::new(); CONCEPT_CLUSTERS.len()];
        let mut trigram_postings: HashMap<[u8; 3], Vec<(u32, f32)>> = HashMap::new();
        let mut doc_sem_norms = vec![0.0_f32; n];

        let mut doc_tri_w: HashMap<[u8; 3], f32> = HashMap::new();
        let mut doc_concept_w = vec![0.0_f32; CONCEPT_CLUSTERS.len()];
        let mut seen_path_toks: HashSet<String> = HashSet::new();
        let mut seen_sym_tok: HashSet<String> = HashSet::new();

        for (doc_idx, (file, entry)) in files_map.iter().enumerate() {
            let doc_id = doc_idx as u32;
            files.push(file.clone());
            languages.push(entry.language.clone());
            token_counts.push(entry.token_count);
            total_tokens = total_tokens.saturating_add(entry.token_count as u64);

            doc_tri_w.clear();
            doc_concept_w.fill(0.0);
            seen_path_toks.clear();
            let mut norm_sq = 0.0_f32;

            for tok in tokenize_identifier(file) {
                if seen_path_toks.insert(tok.clone()) {
                    path_token_postings
                        .entry(tok.clone())
                        .or_default()
                        .push(doc_id);
                }
                norm_sq += 2.0 * 2.0;
                match_concept_clusters(&tok, 2.0, &mut doc_concept_w);
                accumulate_trigrams(&tok, 2.0, &mut doc_tri_w);
            }

            for (sym_idx, sym) in entry.symbols.iter().enumerate() {
                let w = if sym.is_pub { 1.8 } else { 1.2 };
                seen_sym_tok.clear();
                for tok in tokenize_identifier(&sym.name) {
                    if seen_sym_tok.insert(tok.clone()) {
                        symbol_token_postings
                            .entry(tok.clone())
                            .or_default()
                            .push((doc_id, sym_idx as u32));
                    }
                    norm_sq += w * w;
                    match_concept_clusters(&tok, w, &mut doc_concept_w);
                    accumulate_trigrams(&tok, w, &mut doc_tri_w);
                }
            }

            for (term, &tf) in &entry.term_freq {
                term_postings
                    .entry(term.clone())
                    .or_default()
                    .push((doc_id, tf));
                let w = (1.0 + (tf as f32).ln()).min(3.0) * 0.5;
                norm_sq += w * w;
                match_concept_clusters(term, w, &mut doc_concept_w);
            }

            for (cid, &v) in doc_concept_w.iter().enumerate() {
                if v > 0.0 {
                    norm_sq += v * v;
                    concept_postings[cid].push((doc_id, v));
                }
            }
            for (&tri, &v) in &doc_tri_w {
                if v > 0.0 {
                    norm_sq += v * v;
                    trigram_postings.entry(tri).or_default().push((doc_id, v));
                }
            }
            doc_sem_norms[doc_idx] = norm_sq.sqrt();
        }

        let avg_len = (total_tokens as f32 / (n.max(1) as f32)).max(1.0);
        Self {
            files,
            languages,
            token_counts,
            avg_len,
            term_postings,
            path_token_postings,
            symbol_token_postings,
            concept_postings,
            trigram_postings,
            doc_sem_norms,
        }
    }
}

struct IndexRuntimeState {
    rankings: std::collections::VecDeque<CachedRanking>,
    inverted: Option<SearchInvertedIndex>,
    loaded: bool,
    last_refreshed: Option<Instant>,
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
            refresh_lock: Mutex::new(()),
            persist_lock: Arc::new(Mutex::new(())),
            persist_gen: Arc::new(AtomicU64::new(0)),
            state: Mutex::new(IndexRuntimeState {
                loaded,
                rankings: Default::default(),
                inverted: None,
                last_refreshed: None,
                data,
            }),
        }
    }

    pub fn index_path(&self) -> &Path {
        &self.index_path
    }

    /// 工作区发生写入后主动失效内存扫描节流，确保下一次查询立即看到最新改动。
    pub fn invalidate(&self) {
        self.invalidate_files(None);
    }

    // 用户可以保留修改时间，Agent 写入后直接标出需要重新读取的条目。
    pub(crate) fn invalidate_files(&self, changed: Option<&[String]>) {
        let _refresh = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_refreshed = None;
        guard.rankings.clear();
        guard.inverted = None;
        if let Some(paths) = changed {
            for path in paths {
                if let Some(entry) = guard.data.files.get_mut(path) {
                    entry.mtime_ms = u64::MAX;
                }
            }
        } else {
            for entry in guard.data.files.values_mut() {
                entry.mtime_ms = u64::MAX;
            }
        }
    }

    /// 当索引触及文件数上限或跳过超大文件时返回显式覆盖范围提示。
    pub fn coverage_notice(&self) -> Option<String> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.loaded {
            return None;
        }
        let mut parts = Vec::new();
        if guard.data.hit_file_limit {
            parts.push(format!(
                "已达单工作区索引上限（{MAX_INDEXED_FILES} 个文件）"
            ));
        }
        if guard.data.skipped_oversized_files > 0 {
            parts.push(format!(
                "跳过了 {} 个超过 1 MiB 的大文件",
                guard.data.skipped_oversized_files
            ));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!(
                "[索引覆盖提示：{}；如需全量精确匹配请配合 fs_search]",
                parts.join("，")
            ))
        }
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

    /// 查询路径使用的轻量节流刷新：短窗口内未失效时跳过全盘目录遍历，并用刷新锁防止并发查询重复扫盘与写盘竞态。
    fn ensure_fresh_for_query(&self) -> Result<(), String> {
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.loaded
                && guard
                    .last_refreshed
                    .is_some_and(|t| t.elapsed().as_millis() < u128::from(REFRESH_TTL_MS))
            {
                return Ok(());
            }
        }
        let _refresh_guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.loaded
                && guard
                    .last_refreshed
                    .is_some_and(|t| t.elapsed().as_millis() < u128::from(REFRESH_TTL_MS))
            {
                return Ok(());
            }
        }
        self.refresh_incremental_locked(false, false).map(|_| ())
    }

    /// 执行增量扫描与符号提取；仅在有文件新增、修改、删除或 `force=true` 时原子写盘。
    pub fn refresh_incremental(&self, force: bool) -> Result<CodeIndexStats, String> {
        let _refresh_guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_incremental_locked(force, true)
    }

    fn refresh_incremental_locked(
        &self,
        force: bool,
        sync_persist: bool,
    ) -> Result<CodeIndexStats, String> {
        let started = Instant::now();
        let (disk_files, scan_meta) = collect_workspace_indexable_files(&self.workspace_canon);

        // 只复制比对所需的元数据。没有变化时，符号、词频和倒排索引都能继续用。
        let mut remaining: HashMap<_, _> = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .data
                .files
                .iter()
                .map(|(path, f)| (path.clone(), (f.size_bytes, f.mtime_ms)))
                .collect()
        };
        let mut to_parse = Vec::new();
        let mut reused_files = 0usize;
        for (rel, full_path, size_bytes, mtime_ms) in disk_files {
            if !force && remaining.get(&rel) == Some(&(size_bytes, mtime_ms)) {
                remaining.remove(&rel);
                reused_files += 1;
                continue;
            }
            to_parse.push((rel, full_path, size_bytes, mtime_ms));
        }

        // 多核并行读取与解析变更文件，大仓库冷启动提速 3-6 倍
        let updates = index_files_parallel(to_parse);
        for (rel, _) in &updates {
            remaining.remove(rel);
        }
        // 被删除、变成二进制或已无法读取的文件都不能再参与排序。
        let removed_files = remaining.len();
        let reindexed_files = updates.len();
        let indexed_files = reused_files + reindexed_files;
        let mut languages: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_symbols = 0usize;
        let should_persist = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let changed = force
                || !guard.loaded
                || reindexed_files > 0
                || removed_files > 0
                || guard.data.hit_file_limit != scan_meta.hit_file_limit
                || guard.data.skipped_oversized_files != scan_meta.skipped_oversized_files;
            guard.loaded = true;
            guard.last_refreshed = Some(Instant::now());
            if changed {
                guard.rankings.clear();
                guard.inverted = None;
                for path in remaining.keys() {
                    guard.data.files.remove(path);
                }
                guard.data.files.extend(updates);
                guard.data.updated_ms = now_ms();
                guard.data.hit_file_limit = scan_meta.hit_file_limit;
                guard.data.skipped_oversized_files = scan_meta.skipped_oversized_files;
            }
            for f in guard.data.files.values() {
                total_symbols += f.symbols.len();
                *languages.entry(f.language.clone()).or_insert(0) += 1;
            }
            changed
        };

        if should_persist {
            let (snapshot, persist_seq) = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let g = self.persist_gen.fetch_add(1, Ordering::SeqCst) + 1;
                (guard.data.clone(), g)
            };
            if sync_persist {
                let _pguard = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
                if persist_seq >= self.persist_gen.load(Ordering::SeqCst) {
                    save_persisted_index(&self.index_path, &snapshot)?;
                }
            } else {
                // 查询路径不阻塞等待大 JSON 落盘：后台串行原子写盘，且跳过已被更新快照取代的旧落盘
                let path = self.index_path.clone();
                let plock = Arc::clone(&self.persist_lock);
                let pgen = Arc::clone(&self.persist_gen);
                std::thread::spawn(move || {
                    let _pguard = plock.lock().unwrap_or_else(|e| e.into_inner());
                    if persist_seq < pgen.load(Ordering::SeqCst) {
                        return;
                    }
                    let _ = save_persisted_index(&path, &snapshot);
                });
            }
        }

        Ok(CodeIndexStats {
            indexed_files,
            total_symbols,
            reused_files,
            reindexed_files,
            removed_files,
            elapsed_ms: started.elapsed().as_millis() as u64,
            languages,
            hit_file_limit: scan_meta.hit_file_limit,
            skipped_oversized_files: scan_meta.skipped_oversized_files,
        })
    }

    /// 跨工作区检索符号（精确 > 前缀 > 分词 > 子串排序），自动按需增量刷新并走倒排索引加速。
    pub fn query_symbols(
        &self,
        query: &str,
        kind_filter: Option<&str>,
        path_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SymbolSearchHit>, String> {
        self.ensure_fresh_for_query()?;
        let q = query.trim().to_lowercase();
        let q_tokens = tokenize_identifier(query);
        let kind_norm = kind_filter
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty());
        let prefix = normalize_prefix(path_prefix);
        let limit = limit.clamp(1, 100);

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.inverted.is_none() {
            let inv = SearchInvertedIndex::build(&guard.data.files);
            guard.inverted = Some(inv);
        }
        let mut hits = Vec::new();
        // 仅当全部查询词都落在 3-gram 精确覆盖范围内（ASCII 字母数字且长度 3..=14），倒排 + 3-gram 才完整无漏；
        // 含短词（<3）、超长词（>14）或非 ASCII 词且命中数不足 limit 时，回退全量扫描避免漏召回。
        let all_tokens_trigram_covered = !q_tokens.is_empty()
            && q_tokens.iter().all(|tok| {
                tok.is_ascii()
                    && (3..=14).contains(&tok.len())
                    && tok.bytes().all(|b| b.is_ascii_alphanumeric())
            });
        let mut need_full_scan = q_tokens.is_empty();

        if !q_tokens.is_empty()
            && let Some(inv) = guard.inverted.as_ref()
        {
            let mut candidates: HashSet<(u32, u32)> = HashSet::new();
            for tok in &q_tokens {
                if let Some(list) = inv.symbol_token_postings.get(tok) {
                    candidates.extend(list.iter().copied());
                }
            }
            for &(doc_id, sym_idx) in &candidates {
                let Some(file) = inv.files.get(doc_id as usize) else {
                    continue;
                };
                if let Some(pref) = prefix.as_deref()
                    && !file_matches_prefix(file, pref)
                {
                    continue;
                }
                let Some(entry) = guard.data.files.get(file) else {
                    continue;
                };
                let Some(sym) = entry.symbols.get(sym_idx as usize) else {
                    continue;
                };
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
            // 精确词倒排命中数不足 limit（或为空，如搜局部前缀 "myconf"）时，用 3-gram 倒排交集补充候选文档
            if hits.len() < limit {
                let mut tri_docs: HashSet<u32> = HashSet::new();
                for tok in &q_tokens {
                    if !tok.is_ascii()
                        || tok.len() < 3
                        || !tok.bytes().all(|b| b.is_ascii_alphanumeric())
                    {
                        continue;
                    }
                    let mut lists: Vec<&[(u32, f32)]> = Vec::new();
                    let mut missing = false;
                    for win in tok.as_bytes().windows(3).take(12) {
                        let key = [win[0], win[1], win[2]];
                        if let Some(pl) = inv.trigram_postings.get(&key) {
                            lists.push(pl.as_slice());
                        } else {
                            missing = true;
                            break;
                        }
                    }
                    if missing || lists.is_empty() {
                        continue;
                    }
                    lists.sort_by_key(|pl| pl.len());
                    let mut matched: HashSet<u32> = lists[0].iter().map(|&(d, _)| d).collect();
                    for pl in &lists[1..] {
                        let next: HashSet<u32> = pl.iter().map(|&(d, _)| d).collect();
                        matched.retain(|d| next.contains(d));
                        if matched.is_empty() {
                            break;
                        }
                    }
                    tri_docs.extend(matched);
                }
                for doc_id in tri_docs {
                    let Some(file) = inv.files.get(doc_id as usize) else {
                        continue;
                    };
                    if let Some(pref) = prefix.as_deref()
                        && !file_matches_prefix(file, pref)
                    {
                        continue;
                    }
                    let Some(entry) = guard.data.files.get(file) else {
                        continue;
                    };
                    for (sym_idx, sym) in entry.symbols.iter().enumerate() {
                        if candidates.contains(&(doc_id, sym_idx as u32)) {
                            continue;
                        }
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
            }
            if hits.len() < limit && !all_tokens_trigram_covered {
                need_full_scan = true;
            }
        }

        // 若查询词超出了 3-gram 覆盖范围（如 2 字符前缀、中文或超长复合词）且命中不足，回退扫描兜底
        if need_full_scan {
            hits.clear();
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

    /// 混合语义 + BM25 代码检索（RRF 融合）：
    /// 基于内存倒排索引 + 零分配 3-gram + 预计算概念倒排，仅对候选文档计分，
    /// 万级文件首次查询稳定在毫秒级，同时兼顾精确标识符召回与中英文概念检索。
    pub fn search_code(
        &self,
        query: &str,
        path_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CodeSearchHit>, String> {
        self.search_code_internal(query, path_prefix, limit, true)
    }

    /// 纯离线语义概念检索（跨中英工程概念 + 字符 3-gram 余弦相似度），适合不确定精确符号名时的模糊定位。
    pub fn search_semantic(
        &self,
        query: &str,
        path_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CodeSearchHit>, String> {
        self.search_code_internal(query, path_prefix, limit, false)
    }

    fn search_code_internal(
        &self,
        query: &str,
        path_prefix: Option<&str>,
        limit: usize,
        include_bm25: bool,
    ) -> Result<Vec<CodeSearchHit>, String> {
        let q_tokens = tokenize_identifier(query);
        if q_tokens.is_empty() {
            return Err("search 模式需要提供非空 query".to_string());
        }
        self.ensure_fresh_for_query()?;
        let prefix = normalize_prefix(path_prefix);
        let limit = limit.clamp(1, 50);

        let q_expanded_tokens = expand_concept_tokens(&q_tokens);
        let q_sem = QuerySemanticProfile::from_tokens(&q_tokens);

        let scored_files = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // 只复用排序。命中行每次从当前文件读取。
            if let Some(hit) = guard
                .rankings
                .iter()
                .find(|r| r.tokens == q_tokens && r.prefix == prefix && r.hybrid == include_bm25)
            {
                hit.results.iter().take(limit).cloned().collect::<Vec<_>>()
            } else {
                if guard.inverted.is_none() {
                    let inv = SearchInvertedIndex::build(&guard.data.files);
                    guard.inverted = Some(inv);
                }
                let inv = guard.inverted.as_ref().expect("inverted index built");
                let doc_count = inv.files.len().max(1) as f32;
                let avg_len = inv.avg_len;
                let k1 = 1.2_f32;
                let b = 0.75_f32;

                let prefix_ok = |doc_id: u32| -> bool {
                    let Some(pref) = prefix.as_deref() else {
                        return true;
                    };
                    inv.files
                        .get(doc_id as usize)
                        .is_some_and(|f| file_matches_prefix(f, pref))
                };

                // 1. 倒排 BM25（仅遍历命中词的 posting list，O(|postings|)）
                let mut bm25_scores: HashMap<u32, f32> = HashMap::new();
                let mut sym_hits_by_doc: HashMap<u32, Vec<u32>> = HashMap::new();
                if include_bm25 {
                    for tok in &q_tokens {
                        let term_list = inv.term_postings.get(tok);
                        let path_list = inv.path_token_postings.get(tok);
                        let df_v = term_list
                            .map_or(0, Vec::len)
                            .max(path_list.map_or(0, Vec::len))
                            as f32;
                        let idf = ((doc_count - df_v + 0.5) / (df_v + 0.5) + 1.0).ln();

                        if let Some(list) = term_list {
                            for &(doc_id, tf) in list {
                                if !prefix_ok(doc_id) {
                                    continue;
                                }
                                let dl = (inv.token_counts[doc_id as usize] as f32).max(1.0);
                                let tf_f = tf as f32;
                                let delta = idf
                                    * ((tf_f * (k1 + 1.0))
                                        / (tf_f + k1 * (1.0 - b + b * dl / avg_len)));
                                *bm25_scores.entry(doc_id).or_insert(0.0) += delta;
                            }
                        }
                        if let Some(list) = path_list {
                            for &doc_id in list {
                                if prefix_ok(doc_id) {
                                    *bm25_scores.entry(doc_id).or_insert(0.0) += 2.0 * idf.max(0.5);
                                }
                            }
                        }
                        if let Some(list) = inv.symbol_token_postings.get(tok) {
                            for &(doc_id, sym_idx) in list {
                                if !prefix_ok(doc_id) {
                                    continue;
                                }
                                let syms = sym_hits_by_doc.entry(doc_id).or_default();
                                if syms.len() < 5 && !syms.contains(&sym_idx) {
                                    syms.push(sym_idx);
                                    let bonus = guard
                                        .data
                                        .files
                                        .get(&inv.files[doc_id as usize])
                                        .and_then(|e| e.symbols.get(sym_idx as usize))
                                        .map_or(1.2, |s| if s.is_pub { 1.8 } else { 1.2 });
                                    *bm25_scores.entry(doc_id).or_insert(0.0) += bonus;
                                }
                            }
                        }
                    }
                }

                // 2. 倒排稀疏语义余弦相似度（仅累加命中 term / concept / trigram 的文档点积）
                let mut sem_dots: HashMap<u32, f32> = HashMap::new();
                if q_sem.norm > 0.0 {
                    for (tok, qw) in &q_sem.terms {
                        let qw = *qw;
                        if let Some(list) = inv.term_postings.get(tok) {
                            for &(doc_id, tf) in list {
                                if prefix_ok(doc_id) {
                                    let dw = (1.0 + (tf as f32).ln()).min(3.0) * 0.5;
                                    *sem_dots.entry(doc_id).or_insert(0.0) += qw * dw;
                                }
                            }
                        }
                        if let Some(list) = inv.path_token_postings.get(tok) {
                            for &doc_id in list {
                                if prefix_ok(doc_id) {
                                    *sem_dots.entry(doc_id).or_insert(0.0) += qw * 2.0;
                                }
                            }
                        }
                        if let Some(list) = inv.symbol_token_postings.get(tok) {
                            // symbol_token_postings 按 doc_id 单调递增构建；按文档去重避免单文件大量同名测试函数刷分
                            let mut prev_doc: Option<u32> = None;
                            for &(doc_id, _) in list {
                                if prev_doc == Some(doc_id) {
                                    continue;
                                }
                                prev_doc = Some(doc_id);
                                if prefix_ok(doc_id) {
                                    *sem_dots.entry(doc_id).or_insert(0.0) += qw * 1.5;
                                }
                            }
                        }
                    }
                    for &(cid, qw) in &q_sem.concepts {
                        if let Some(list) = inv.concept_postings.get(cid) {
                            for &(doc_id, dw) in list {
                                if prefix_ok(doc_id) {
                                    *sem_dots.entry(doc_id).or_insert(0.0) += qw * dw;
                                }
                            }
                        }
                    }
                    for &(tri, qw) in &q_sem.trigrams {
                        if let Some(list) = inv.trigram_postings.get(&tri) {
                            if prefix.is_none() && list.len() > 4_096 {
                                continue;
                            }
                            for &(doc_id, dw) in list {
                                if prefix_ok(doc_id) {
                                    *sem_dots.entry(doc_id).or_insert(0.0) += qw * dw;
                                }
                            }
                        }
                    }
                }

                let mut bm25_ranked: Vec<(u32, f32)> = bm25_scores.into_iter().collect();
                bm25_ranked.sort_by(|a, b| {
                    b.1.partial_cmp(&a.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| inv.files[a.0 as usize].cmp(&inv.files[b.0 as usize]))
                });

                let mut sem_ranked: Vec<(u32, f32)> = sem_dots
                    .into_iter()
                    .filter_map(|(doc_id, dot)| {
                        let d_norm = inv.doc_sem_norms[doc_id as usize];
                        if d_norm <= 0.0 {
                            return None;
                        }
                        let cos = (dot / (q_sem.norm * d_norm)).min(1.0);
                        (cos > 0.05).then_some((doc_id, cos))
                    })
                    .collect();
                sem_ranked.sort_by(|a, b| {
                    b.1.partial_cmp(&a.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| inv.files[a.0 as usize].cmp(&inv.files[b.0 as usize]))
                });

                // 3. Reciprocal Rank Fusion (RRF, k=60)
                const RRF_K: f32 = 60.0;
                let mut fused: HashMap<u32, f32> = HashMap::new();
                if include_bm25 {
                    for (rank, &(doc_id, raw_bm25)) in bm25_ranked.iter().take(200).enumerate() {
                        let rrf = 1.25 / (RRF_K + (rank + 1) as f32);
                        let bonus = (raw_bm25 / (raw_bm25 + 10.0)) * 0.01;
                        *fused.entry(doc_id).or_insert(0.0) += rrf + bonus;
                    }
                    for (rank, &(doc_id, raw_sem)) in sem_ranked.iter().take(200).enumerate() {
                        let rrf = 0.85 / (RRF_K + (rank + 1) as f32);
                        let bonus = raw_sem * 0.005;
                        *fused.entry(doc_id).or_insert(0.0) += rrf + bonus;
                    }
                } else {
                    for (doc_id, raw_sem) in sem_ranked.into_iter().take(200) {
                        fused.insert(doc_id, raw_sem);
                    }
                }

                let mut ranked_ids: Vec<(u32, f32)> = fused.into_iter().collect();
                ranked_ids.sort_by(|a, b| {
                    b.1.partial_cmp(&a.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| inv.files[a.0 as usize].cmp(&inv.files[b.0 as usize]))
                });
                ranked_ids.truncate(50);

                let mut results: Vec<RankedFile> = ranked_ids
                    .into_iter()
                    .map(|(doc_id, score)| {
                        let file = inv.files[doc_id as usize].clone();
                        let lang = inv.languages[doc_id as usize].clone();
                        let mut matched_symbols = Vec::new();
                        if let Some(entry) = guard.data.files.get(&file) {
                            if let Some(sym_idxs) = sym_hits_by_doc.get(&doc_id) {
                                for &si in sym_idxs {
                                    if let Some(sym) = entry.symbols.get(si as usize) {
                                        matched_symbols
                                            .push(format!("{} (L{})", sym.name, sym.start_line));
                                    }
                                }
                            }
                            if matched_symbols.is_empty() {
                                for sym in &entry.symbols {
                                    let sym_low = sym.name.to_lowercase();
                                    if (q_tokens.iter().any(|t| sym_low.contains(t))
                                        || q_expanded_tokens.iter().any(|t| sym_low.contains(t)))
                                        && matched_symbols.len() < 5
                                    {
                                        matched_symbols
                                            .push(format!("{} (L{})", sym.name, sym.start_line));
                                    }
                                }
                            }
                        }
                        let display_score = if include_bm25 { score * 100.0 } else { score };
                        (file, lang, display_score, matched_symbols)
                    })
                    .collect();

                if query.len() <= 1024 {
                    guard.rankings.truncate(15);
                    guard.rankings.push_front(CachedRanking {
                        tokens: q_tokens.clone(),
                        prefix,
                        hybrid: include_bm25,
                        results: results.clone(),
                    });
                }
                results.truncate(limit);
                results
            }
        };

        let mut line_tokens = q_tokens.clone();
        for tok in q_expanded_tokens {
            if !line_tokens.contains(&tok) && line_tokens.len() < 16 {
                line_tokens.push(tok);
            }
        }
        let mut hits = Vec::with_capacity(scored_files.len());
        for (file, language, score, matched_symbols) in scored_files {
            let full = self.workspace_canon.join(&file);
            let matched_lines = extract_matching_lines(&full, &line_tokens, 3);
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

    /// 输出紧凑仓库骨架图（Aider 风格跨文件符号引用图 PageRank 排序）：
    /// 1. 收集全仓库各文件定义的公开符号与模块名，构建有向引用图 `u -> v`；
    /// 2. 迭代计算 PageRank（d=0.85，含悬挂节点再分配与路径前缀个性化权重）；
    /// 3. 按中心度展示最核心文件与关键符号。
    pub fn repo_map(
        &self,
        path_prefix: Option<&str>,
        max_files: usize,
        max_symbols_per_file: usize,
    ) -> Result<String, String> {
        self.ensure_fresh_for_query()?;
        let prefix = normalize_prefix(path_prefix);
        let max_files = max_files.clamp(1, 80);
        let max_symbols_per_file = max_symbols_per_file.clamp(1, 20);

        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let all_files: Vec<(&str, &IndexedFileEntry)> = guard
            .data
            .files
            .iter()
            .map(|(k, v)| (k.as_str(), v))
            .collect();
        if all_files.is_empty() {
            return Ok("当前范围内未索引到符号。".to_string());
        }

        let pagerank_scores = compute_citation_pagerank(&all_files, prefix.as_deref());

        let mut ranked: Vec<(&str, &IndexedFileEntry, f64)> = Vec::new();
        for (idx, (file, entry)) in all_files.iter().enumerate() {
            if let Some(pref) = prefix.as_deref()
                && !file_matches_prefix(file, pref)
            {
                continue;
            }
            if entry.symbols.is_empty() {
                continue;
            }
            let pr = pagerank_scores.get(idx).copied().unwrap_or(0.0);
            let pub_bonus = (entry.symbols.iter().filter(|s| s.is_pub).count() as f64) * 1e-4;
            ranked.push((*file, *entry, pr + pub_bonus));
        }

        ranked.sort_by(|a, b| {
            b.2.partial_cmp(&a.2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(b.0))
        });
        ranked.truncate(max_files);

        if ranked.is_empty() {
            return Ok("当前范围内未索引到符号。".to_string());
        }

        let total_files = guard.data.files.len();
        let total_symbols: usize = guard.data.files.values().map(|f| f.symbols.len()).sum();
        let mut out = format!(
            "仓库骨架（PageRank 引用图排序 · 总计 {total_files} 文件 / {total_symbols} 符号，展示 Top {} 文件）\n",
            ranked.len()
        );
        for (file, entry, score) in ranked {
            out.push_str(&format!(
                "\n{file} ({}, rank={:.3})\n",
                entry.language,
                score * 100.0
            ));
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
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建索引目录失败: {e}"))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> Result<(), String> {
        let file = File::create(&tmp).map_err(|e| format!("创建临时索引文件失败: {e}"))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        serde_json::to_writer(&mut writer, idx).map_err(|e| format!("序列化索引失败: {e}"))?;
        writer
            .flush()
            .map_err(|e| format!("刷新临时索引文件失败: {e}"))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("替换索引文件失败: {err}"));
    }
    Ok(())
}

type DiskFileEntry = (String, PathBuf, u64, u64);

/// 优先利用 `git ls-files -co --exclude-standard -z` 毫秒级获取受 `.gitignore` 过滤的文件清单，
/// 再多核并行 stat；非 Git 仓库自动回退目录遍历。
fn collect_workspace_indexable_files(root: &Path) -> (Vec<DiskFileEntry>, ScanCoverage) {
    if let Some(res) = try_collect_via_git_ls_files(root) {
        return res;
    }
    let mut disk_files = Vec::new();
    let mut cov = ScanCoverage::default();
    collect_indexable_files(root, root, &mut disk_files, &mut cov);
    disk_files.sort_by(|a, b| a.0.cmp(&b.0));
    (disk_files, cov)
}

fn try_collect_via_git_ls_files(root: &Path) -> Option<(Vec<DiskFileEntry>, ScanCoverage)> {
    // 兼容工作区本身是 Git 大仓子目录的场景（向上查找 .git，避免非 Git 临时目录多启 git 进程）
    if !root.ancestors().any(|p| p.join(".git").exists()) {
        return None;
    }
    let out = Command::new("git")
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut candidate_rels: Vec<String> = Vec::new();
    for raw in out.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(rel_raw) = std::str::from_utf8(raw) else {
            continue;
        };
        let rel = rel_raw.replace('\\', "/");
        if rel.split('/').any(|seg| SKIP_DIRS.contains(&seg)) {
            continue;
        }
        if !is_indexable_extension(Path::new(&rel)) {
            continue;
        }
        candidate_rels.push(rel);
    }
    candidate_rels.sort();
    candidate_rels.dedup();

    let mut cov = ScanCoverage::default();
    let mut files = Vec::with_capacity(candidate_rels.len().min(MAX_INDEXED_FILES));
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);

    if candidate_rels.len() < 128 || threads <= 1 {
        for rel in candidate_rels {
            let full = root.join(&rel);
            let Ok(meta) = fs::symlink_metadata(&full) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let size = meta.len();
            if size > MAX_FILE_BYTES {
                cov.skipped_oversized_files += 1;
                continue;
            }
            if files.len() >= MAX_INDEXED_FILES {
                cov.hit_file_limit = true;
                break;
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            files.push((rel, full, size, mtime_ms));
        }
        return Some((files, cov));
    }

    // 分批并行 stat：十万级超大仓库不会在截断 MAX_INDEXED_FILES 前白跑全部文件的 metadata 系统调用
    let mut offset = 0usize;
    let mut batch_cap = MAX_INDEXED_FILES + 512;
    while offset < candidate_rels.len() && files.len() < MAX_INDEXED_FILES {
        let end = (offset + batch_cap).min(candidate_rels.len());
        let batch = &candidate_rels[offset..end];
        offset = end;
        batch_cap = 4096;

        let chunk_size = batch.len().div_ceil(threads);
        let mut per_chunk: Vec<(Vec<DiskFileEntry>, usize)> = vec![(Vec::new(), 0); threads];
        std::thread::scope(|s| {
            for (slot, chunk) in per_chunk.iter_mut().zip(batch.chunks(chunk_size)) {
                s.spawn(move || {
                    let mut local = Vec::with_capacity(chunk.len());
                    let mut oversized = 0usize;
                    for rel in chunk {
                        let full = root.join(rel);
                        let Ok(meta) = fs::symlink_metadata(&full) else {
                            continue;
                        };
                        if meta.file_type().is_symlink() || !meta.is_file() {
                            continue;
                        }
                        let size = meta.len();
                        if size > MAX_FILE_BYTES {
                            oversized += 1;
                            continue;
                        }
                        let mtime_ms = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        local.push((rel.clone(), full, size, mtime_ms));
                    }
                    *slot = (local, oversized);
                });
            }
        });
        for (local, oversized) in per_chunk {
            cov.skipped_oversized_files += oversized;
            for item in local {
                if files.len() >= MAX_INDEXED_FILES {
                    cov.hit_file_limit = true;
                    break;
                }
                files.push(item);
            }
            if cov.hit_file_limit {
                break;
            }
        }
    }
    if !cov.hit_file_limit && offset < candidate_rels.len() {
        for rel in &candidate_rels[offset..] {
            let full = root.join(rel);
            if let Ok(meta) = fs::symlink_metadata(&full)
                && !meta.file_type().is_symlink()
                && meta.is_file()
                && meta.len() <= MAX_FILE_BYTES
            {
                cov.hit_file_limit = true;
                break;
            }
        }
    }
    Some((files, cov))
}

/// 多核并行读取并解析变更文件（少于 32 个文件直接单线程执行，避免线程创建开销）。
fn index_files_parallel(
    to_parse: Vec<(String, PathBuf, u64, u64)>,
) -> Vec<(String, IndexedFileEntry)> {
    if to_parse.is_empty() {
        return Vec::new();
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    if to_parse.len() < 32 || threads <= 1 {
        let mut out = Vec::with_capacity(to_parse.len());
        for (rel, full_path, size_bytes, mtime_ms) in to_parse {
            let Ok(text) = fs::read_to_string(&full_path) else {
                continue;
            };
            if text.contains('\0') {
                continue;
            }
            let entry = index_single_file(&rel, &text, size_bytes, mtime_ms);
            out.push((rel, entry));
        }
        return out;
    }

    let chunk_size = to_parse.len().div_ceil(threads);
    let mut results: Vec<Vec<(String, IndexedFileEntry)>> = vec![Vec::new(); threads];
    std::thread::scope(|s| {
        for (slot, chunk) in results.iter_mut().zip(to_parse.chunks(chunk_size)) {
            s.spawn(move || {
                let mut local = Vec::with_capacity(chunk.len());
                for (rel, full_path, size_bytes, mtime_ms) in chunk {
                    let Ok(text) = fs::read_to_string(full_path) else {
                        continue;
                    };
                    if text.contains('\0') {
                        continue;
                    }
                    let entry = index_single_file(rel, &text, *size_bytes, *mtime_ms);
                    local.push((rel.clone(), entry));
                }
                *slot = local;
            });
        }
    });
    results.into_iter().flatten().collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Default)]
struct ScanCoverage {
    hit_file_limit: bool,
    skipped_oversized_files: usize,
}

fn collect_indexable_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf, u64, u64)>,
    cov: &mut ScanCoverage,
) {
    if out.len() >= MAX_INDEXED_FILES {
        cov.hit_file_limit = true;
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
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
            collect_indexable_files(root, &path, out, cov);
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
            cov.skipped_oversized_files += 1;
            continue;
        }
        if out.len() >= MAX_INDEXED_FILES {
            cov.hit_file_limit = true;
            return;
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
    let (term_freq, token_count) = build_term_freq(text, &symbols);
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
    RUST_TS_PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut p = Parser::new();
            if p.set_language(&tree_sitter_rust::LANGUAGE.into()).is_ok() {
                *slot = Some(p);
            }
        }
        let Some(parser) = slot.as_mut() else {
            return (Vec::new(), Vec::new());
        };
        let Some(tree) = parser.parse(text, None) else {
            return (Vec::new(), Vec::new());
        };
        let src = text.as_bytes();
        let mut symbols = Vec::new();
        let mut imports = Vec::new();
        walk_rust_node(tree.root_node(), src, "", &mut symbols, &mut imports);
        (symbols, imports)
    })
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

thread_local! {
    static RUST_TS_PARSER: RefCell<Option<Parser>> = const { RefCell::new(None) };
    static GO_TS_PARSER: RefCell<Option<Parser>> = const { RefCell::new(None) };
}

fn extract_go_symbols_and_imports(text: &str) -> (Vec<IndexedSymbol>, Vec<String>) {
    GO_TS_PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut p = Parser::new();
            if p.set_language(&tree_sitter_go::LANGUAGE.into()).is_ok() {
                *slot = Some(p);
            }
        }
        let Some(parser) = slot.as_mut() else {
            return (Vec::new(), Vec::new());
        };
        let Some(tree) = parser.parse(text, None) else {
            return (Vec::new(), Vec::new());
        };
        let src = text.as_bytes();
        let mut symbols = Vec::new();
        let mut imports = Vec::new();
        walk_go_node(tree.root_node(), src, &mut symbols, &mut imports);
        (symbols, imports)
    })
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

fn is_index_stopword(tok: &str) -> bool {
    matches!(
        tok,
        "pub"
            | "fn"
            | "let"
            | "mut"
            | "const"
            | "return"
            | "self"
            | "impl"
            | "struct"
            | "enum"
            | "use"
            | "mod"
            | "for"
            | "if"
            | "else"
            | "match"
            | "true"
            | "false"
            | "var"
            | "def"
            | "class"
            | "import"
            | "from"
            | "async"
            | "await"
            | "none"
            | "null"
            | "void"
            | "this"
            | "that"
            | "the"
            | "and"
    )
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn build_term_freq(text: &str, symbols: &[IndexedSymbol]) -> (BTreeMap<String, u32>, u32) {
    let mut counts: HashMap<String, u32> = HashMap::new();
    let mut total = 0u32;
    for tok in tokenize_identifier(text) {
        total = total.saturating_add(1);
        if is_index_stopword(&tok) {
            continue;
        }
        *counts.entry(tok).or_insert(0) += 1;
    }
    let mut selected: BTreeMap<String, u32> = BTreeMap::new();
    // 1. 先确保所有符号拆分出的词必留，防止高频语法词挤掉符号或低频唯一标识符。
    for sym in symbols {
        for tok in tokenize_identifier(&sym.name) {
            if !is_index_stopword(&tok) {
                let c = counts.get(&tok).copied().unwrap_or(1).max(1);
                selected.insert(tok, c);
            }
        }
    }
    // 2. 剩余配额一半留给高频主题词，一半留给低频高辨识度词（如仅出现 1-2 次的报错词或业务函数名）。
    let mut remaining: Vec<(String, u32)> = counts
        .into_iter()
        .filter(|(k, _)| !selected.contains_key(k))
        .collect();
    if selected.len() + remaining.len() <= MAX_TERMS_PER_FILE {
        for (k, v) in remaining {
            selected.insert(k, v);
        }
        return (selected, total);
    }
    let budget = MAX_TERMS_PER_FILE.saturating_sub(selected.len());
    let high_budget = budget / 2;
    let rare_budget = budget - high_budget;

    remaining.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (k, v) in remaining.iter().take(high_budget) {
        selected.insert(k.clone(), *v);
    }
    // 从后半段按出现次数升序（1 次、2 次……）补充低频唯一词，优先保留更长/更有辨识度的词。
    let mut rare_pool: Vec<(String, u32)> = remaining.into_iter().skip(high_budget).collect();
    rare_pool.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.0.len().cmp(&a.0.len()))
            .then_with(|| a.0.cmp(&b.0))
    });
    for (k, v) in rare_pool.into_iter().take(rare_budget) {
        selected.insert(k, v);
    }
    (selected, total)
}

/// 按非字母数字、snake_case、camelCase/缩写词边界以及 CJK/Unicode 分词并转小写。
fn tokenize_identifier(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_ascii_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let run = &chars[start..i];
            let mut parts: Vec<String> = Vec::new();
            let mut cur = String::new();
            for j in 0..run.len() {
                let c = run[j];
                let prev_lower_or_digit =
                    j > 0 && (run[j - 1].is_ascii_lowercase() || run[j - 1].is_ascii_digit());
                let prev_upper = j > 0 && run[j - 1].is_ascii_uppercase();
                let next_lower = j + 1 < run.len() && run[j + 1].is_ascii_lowercase();
                if c.is_ascii_uppercase()
                    && ((prev_lower_or_digit) || (prev_upper && next_lower))
                    && !cur.is_empty()
                {
                    parts.push(std::mem::take(&mut cur));
                }
                cur.push(c.to_ascii_lowercase());
            }
            if !cur.is_empty() {
                parts.push(cur);
            }
            for p in &parts {
                if p.len() >= 2 {
                    tokens.push(p.clone());
                }
            }
            if parts.len() >= 2 {
                let whole: String = run.iter().map(|c| c.to_ascii_lowercase()).collect();
                if whole.len() >= 2 && whole.len() <= 64 {
                    tokens.push(whole);
                }
            }
        } else if is_cjk_char(ch) {
            let start = i;
            while i < chars.len() && is_cjk_char(chars[i]) {
                i += 1;
            }
            let run = &chars[start..i];
            if run.len() == 1 {
                tokens.push(run[0].to_string());
            } else {
                for w in run.windows(2) {
                    let mut bi = String::with_capacity(8);
                    bi.push(w[0]);
                    bi.push(w[1]);
                    tokens.push(bi);
                }
                if run.len() >= 3 && run.len() <= 6 {
                    tokens.push(run.iter().collect());
                }
            }
        } else if ch.is_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_alphanumeric() && !is_cjk_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i]
                .iter()
                .flat_map(|c| c.to_lowercase())
                .collect();
            if word.chars().count() >= 2 {
                tokens.push(word);
            }
        } else {
            i += 1;
        }
    }
    tokens
}

fn score_symbol(q_lower: &str, q_tokens: &[String], sym: &IndexedSymbol) -> u32 {
    if q_lower.is_empty() {
        return if sym.is_pub { 2 } else { 1 };
    }
    let name_lower = sym.name.to_lowercase();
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
        let lower = line.to_lowercase();
        if q_tokens.iter().any(|tok| lower.contains(tok)) {
            lines.push(format!("L{}: {}", idx + 1, compact_single_line(line, 120)));
            if lines.len() >= max_lines {
                break;
            }
        }
    }
    lines
}

/// 跨中英文软件工程概念聚类表，用于零依赖离线语义向量展开。
const CONCEPT_CLUSTERS: &[(&str, &[&str])] = &[
    (
        "c:auth",
        &[
            "auth",
            "oauth",
            "jwt",
            "token",
            "login",
            "credential",
            "apikey",
            "secret",
            "hmac",
            "sign",
            "verify",
            "鉴权",
            "认证",
            "登录",
            "令牌",
            "密钥",
            "签名",
        ],
    ),
    (
        "c:cache",
        &[
            "cache", "lru", "ttl", "memo", "evict", "redis", "缓存", "淘汰",
        ],
    ),
    (
        "c:retry",
        &[
            "retry", "backoff", "timeout", "circuit", "breaker", "fallback", "重试", "退避",
            "超时", "熔断", "降级",
        ],
    ),
    (
        "c:route",
        &[
            "route", "router", "endpoint", "handler", "dispatch", "http", "request", "路由",
            "接口", "请求", "分发",
        ],
    ),
    (
        "c:database",
        &[
            "db",
            "database",
            "sql",
            "query",
            "schema",
            "migrate",
            "store",
            "persist",
            "数据库",
            "持久",
            "存储",
        ],
    ),
    (
        "c:ui",
        &[
            "ui", "layout", "render", "theme", "modal", "drawer", "panel", "button", "widget",
            "界面", "布局", "渲染", "主题", "弹窗", "抽屉", "组件",
        ],
    ),
    (
        "c:sandbox",
        &[
            "sandbox",
            "seatbelt",
            "permission",
            "policy",
            "grant",
            "approve",
            "approval",
            "沙箱",
            "权限",
            "策略",
            "审批",
            "授权",
        ],
    ),
    (
        "c:lsp",
        &[
            "lsp",
            "diagnostic",
            "symbol",
            "rename",
            "hover",
            "definition",
            "reference",
            "语言服务",
            "诊断",
            "符号",
            "重命名",
            "跳转",
        ],
    ),
    (
        "c:git",
        &[
            "git",
            "branch",
            "commit",
            "worktree",
            "diff",
            "patch",
            "merge",
            "stash",
            "分支",
            "提交",
            "工作树",
            "补丁",
            "合并",
        ],
    ),
    (
        "c:stream",
        &[
            "stream",
            "sse",
            "delta",
            "chunk",
            "websocket",
            "async",
            "流式",
            "增量",
            "推送",
        ],
    ),
    (
        "c:memory",
        &[
            "memory",
            "compact",
            "summary",
            "context",
            "history",
            "recall",
            "记忆",
            "压缩",
            "摘要",
            "上下文",
            "历史",
        ],
    ),
    (
        "c:subagent",
        &[
            "subagent",
            "agent",
            "parallel",
            "worker",
            "delegate",
            "explore",
            "review",
            "子代理",
            "并行",
            "后台",
            "审查",
            "探索",
        ],
    ),
    (
        "c:hook",
        &[
            "hook",
            "lifecycle",
            "trigger",
            "pretool",
            "posttool",
            "钩子",
            "生命周期",
            "触发",
        ],
    ),
    (
        "c:cron",
        &[
            "cron",
            "schedule",
            "timer",
            "automation",
            "periodic",
            "定时",
            "调度",
            "自动化",
        ],
    ),
    (
        "c:browser",
        &[
            "browser",
            "headless",
            "chrome",
            "chromium",
            "screenshot",
            "dom",
            "浏览器",
            "无头",
            "截图",
        ],
    ),
    (
        "c:search",
        &[
            "search", "index", "bm25", "semantic", "vector", "pagerank", "repomap", "搜索", "检索",
            "索引", "语义", "骨架",
        ],
    ),
    (
        "c:billing",
        &[
            "pay", "payment", "billing", "invoice", "cost", "budget", "usd", "price", "支付",
            "结算", "对账", "费用", "预算",
        ],
    ),
];

fn expand_concept_tokens(tokens: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in tokens {
        for (_, words) in CONCEPT_CLUSTERS {
            if words
                .iter()
                .any(|w| tok.contains(w) || w.contains(tok.as_str()))
            {
                for w in *words {
                    if w.is_ascii() && w.len() >= 3 {
                        let s = w.to_string();
                        if !out.contains(&s) {
                            out.push(s);
                        }
                    }
                }
            }
        }
    }
    out
}

struct QuerySemanticProfile {
    terms: Vec<(String, f32)>,
    concepts: Vec<(usize, f32)>,
    trigrams: Vec<([u8; 3], f32)>,
    norm: f32,
}

impl QuerySemanticProfile {
    fn from_tokens(tokens: &[String]) -> Self {
        let mut term_w: HashMap<String, f32> = HashMap::new();
        let mut concept_w = vec![0.0_f32; CONCEPT_CLUSTERS.len()];
        let mut tri_w: HashMap<[u8; 3], f32> = HashMap::new();
        for tok in tokens {
            accumulate_doc_sem_token(tok, 1.0, &mut term_w, &mut concept_w, &mut tri_w);
        }
        let mut norm_sq = 0.0_f32;
        let terms: Vec<(String, f32)> = term_w
            .into_iter()
            .inspect(|(_, v)| norm_sq += v * v)
            .collect();
        let concepts: Vec<(usize, f32)> = concept_w
            .into_iter()
            .enumerate()
            .filter(|(_, v)| *v > 0.0)
            .inspect(|(_, v)| norm_sq += v * v)
            .collect();
        let trigrams: Vec<([u8; 3], f32)> = tri_w
            .into_iter()
            .inspect(|(_, v)| norm_sq += v * v)
            .collect();
        Self {
            terms,
            concepts,
            trigrams,
            norm: norm_sq.sqrt(),
        }
    }
}

fn concept_keyword_index() -> &'static HashMap<&'static str, Vec<usize>> {
    static MAP: OnceLock<HashMap<&'static str, Vec<usize>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<&'static str, Vec<usize>> = HashMap::new();
        for (cid, (_, words)) in CONCEPT_CLUSTERS.iter().enumerate() {
            for &w in *words {
                let entry = map.entry(w).or_default();
                if !entry.contains(&cid) {
                    entry.push(cid);
                }
            }
        }
        map
    })
}

fn match_concept_clusters(tok: &str, weight: f32, concept_w: &mut [f32]) {
    if tok.len() < 2 {
        return;
    }
    if let Some(cids) = concept_keyword_index().get(tok) {
        for &cid in cids {
            concept_w[cid] += weight * 1.4;
        }
        return;
    }
    // 仅对非 ASCII（如中文复合词“登录鉴权”）做短子串聚类匹配；纯 ASCII 标识符已在分词阶段拆词，O(1) 精确查表即可覆盖
    if !tok.is_ascii() {
        for (cid, (_, words)) in CONCEPT_CLUSTERS.iter().enumerate() {
            if words
                .iter()
                .any(|w| !w.is_ascii() && (tok.contains(w) || w.contains(tok)))
            {
                concept_w[cid] += weight * 1.4;
            }
        }
    }
}

fn accumulate_trigrams(tok: &str, weight: f32, tri_w: &mut HashMap<[u8; 3], f32>) {
    if tok.is_ascii() && tok.len() >= 3 {
        let bytes = tok.as_bytes();
        if bytes.iter().all(|b| b.is_ascii_alphanumeric()) {
            for win in bytes.windows(3).take(12) {
                let key = [win[0], win[1], win[2]];
                *tri_w.entry(key).or_insert(0.0) += weight * 0.25;
            }
        }
    }
}

fn accumulate_doc_sem_token(
    tok: &str,
    weight: f32,
    term_w: &mut HashMap<String, f32>,
    concept_w: &mut [f32],
    tri_w: &mut HashMap<[u8; 3], f32>,
) {
    if tok.is_empty() {
        return;
    }
    *term_w.entry(tok.to_string()).or_insert(0.0) += weight;
    match_concept_clusters(tok, weight, concept_w);
    accumulate_trigrams(tok, weight, tri_w);
}

/// 稠密向量余弦相似度（供可选外部 OpenAI `/v1/embeddings` 向量重排使用）。
pub fn dense_cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let mut na = 0.0_f32;
    let mut nb = 0.0_f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 { 0.0 } else { dot / denom }
}

/// 基于跨文件符号定义与引用的有向图计算 PageRank 中心度（Aider RepoMap 算法）。
fn compute_citation_pagerank(
    files: &[(&str, &IndexedFileEntry)],
    path_prefix: Option<&str>,
) -> Vec<f64> {
    let n = files.len();
    if n == 0 {
        return Vec::new();
    }

    // 1. 建“完整标识符 -> 定义所在文件”倒排表，并保存多词符号的分词签名供正文 term_freq 匹配
    let mut ident_defs: HashMap<String, Vec<(usize, f64)>> = HashMap::new();
    let mut multi_token_defs: Vec<(usize, f64, Vec<String>)> = Vec::new();
    for (idx, (file, entry)) in files.iter().enumerate() {
        if let Some(stem) = Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            && stem.len() >= 3
            && !matches!(stem.as_str(), "mod" | "lib" | "main" | "index" | "init")
        {
            ident_defs.entry(stem.clone()).or_default().push((idx, 2.2));
            let parts = tokenize_identifier(&stem);
            if parts.len() >= 2 {
                multi_token_defs.push((idx, 1.4, parts));
            }
        }
        for sym in &entry.symbols {
            let name_low = sym.name.to_ascii_lowercase();
            if name_low.len() < 3
                || matches!(
                    name_low.as_str(),
                    "new" | "default" | "run" | "get" | "set" | "fmt" | "from" | "into" | "drop"
                )
            {
                continue;
            }
            let w = if sym.is_pub { 1.8 } else { 0.8 };
            ident_defs.entry(name_low).or_default().push((idx, w));
            let parts = tokenize_identifier(&sym.name);
            if parts.len() >= 2 {
                multi_token_defs.push((idx, w, parts));
            }
        }
    }

    // 为多词复合符号按最长锚点词建倒排索引，避免大仓库 O(F * S) 全量扫描
    let mut anchor_to_multi: HashMap<String, Vec<usize>> = HashMap::new();
    for (def_idx, (_, _, parts)) in multi_token_defs.iter().enumerate() {
        if let Some(anchor) = parts.iter().max_by_key(|p| p.len()) {
            anchor_to_multi
                .entry(anchor.clone())
                .or_default()
                .push(def_idx);
        }
    }

    // 2. 构建有向加权邻接表：u -> [(v, weight)]
    let mut out_edges: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    for (u, (_, entry)) in files.iter().enumerate() {
        let mut edge_acc: HashMap<usize, f64> = HashMap::new();
        // 显式 import 语句：保留下划线完整标识符（如 auth_token / verify_oauth_token）
        for imp in &entry.imports {
            for seg in imp.split(|c: char| !c.is_alphanumeric() && c != '_') {
                let seg_low = seg.to_ascii_lowercase();
                if seg_low.len() < 3 {
                    continue;
                }
                if let Some(defs) = ident_defs.get(&seg_low)
                    && defs.len() <= 32
                {
                    let damp = 1.0 / (defs.len() as f64);
                    for &(v, def_w) in defs {
                        if v != u {
                            *edge_acc.entry(v).or_insert(0.0) += 3.0 * def_w * damp;
                        }
                    }
                }
            }
        }
        // 正文词袋单标识符引用 + 复合标识符锚点索引匹配
        for (term, tf) in &entry.term_freq {
            if let Some(defs) = ident_defs.get(term)
                && defs.len() <= 8
            {
                let damp = 1.0 / (defs.len() as f64);
                let tf_w = (1.0 + (*tf as f64).ln()).min(3.0);
                for &(v, def_w) in defs {
                    if v != u {
                        *edge_acc.entry(v).or_insert(0.0) += tf_w * def_w * damp;
                    }
                }
            }
            if let Some(cand_indices) = anchor_to_multi.get(term)
                && cand_indices.len() <= 32
            {
                for &def_idx in cand_indices {
                    let (v, def_w, ref parts) = multi_token_defs[def_idx];
                    if v != u && parts.iter().all(|p| entry.term_freq.contains_key(p)) {
                        *edge_acc.entry(v).or_insert(0.0) += 1.2 * def_w;
                    }
                }
            }
        }
        out_edges[u] = edge_acc.into_iter().collect();
    }

    // 3. 个性化先验向量（有 path_prefix 时聚焦子目录，否则均匀）
    let mut personal = vec![0.0_f64; n];
    let mut p_sum = 0.0_f64;
    for (idx, (file, _)) in files.iter().enumerate() {
        let w = match path_prefix {
            Some(pref) if file_matches_prefix(file, pref) => 3.0,
            Some(_) => 0.25,
            None => 1.0,
        };
        personal[idx] = w;
        p_sum += w;
    }
    for v in &mut personal {
        *v /= p_sum.max(1.0);
    }

    // 4. 15 轮 PageRank 迭代（d = 0.85，正确处理无出边悬挂节点）
    let d = 0.85_f64;
    let mut rank = personal.clone();
    let out_sums: Vec<f64> = out_edges
        .iter()
        .map(|edges| edges.iter().map(|(_, w)| *w).sum())
        .collect();

    for _ in 0..15 {
        let mut next = vec![0.0_f64; n];
        let mut dangling_sum = 0.0_f64;
        for u in 0..n {
            if out_sums[u] <= 0.0 {
                dangling_sum += rank[u];
            } else {
                let share = d * rank[u] / out_sums[u];
                for &(v, w) in &out_edges[u] {
                    next[v] += share * w;
                }
            }
        }
        let base_factor = (1.0 - d) + d * dangling_sum;
        for i in 0..n {
            next[i] += base_factor * personal[i];
        }
        rank = next;
    }
    rank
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
    fn explicit_invalidation_refreshes_same_size_file_with_preserved_mtime() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        fs::create_dir(&root).unwrap();
        let path = root.join("sample.rs");
        fs::write(&path, "pub fn apple() {}").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let mgr = CodeIndexManager::open(root, temp.path().to_owned());
        for _ in 0..2 {
            assert_eq!(
                mgr.query_symbols("apple", None, None, 5).unwrap()[0].name,
                "apple"
            );
            assert!(!mgr.search_code("apple", None, 5).unwrap().is_empty());
        }
        fs::write(&path, "pub fn grape() {}").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        mgr.invalidate();
        assert!(
            mgr.query_symbols("apple", None, None, 5)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            mgr.search_code("grape", None, 5).unwrap()[0].file,
            "sample.rs"
        );
        fs::write(&path, b"\0binary").unwrap();
        assert_eq!(mgr.refresh_incremental(false).unwrap().removed_files, 1);
        assert!(mgr.search_code("grape", None, 5).unwrap().is_empty());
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

    #[test]
    fn unicode_chinese_camelcase_and_rare_term_search_with_coverage_notice() {
        let root = temp_dir("unicode-camel");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(ws.join("src")).unwrap();

        // 构造包含大量常见词 + 单个低频业务函数 + 中文注释的文件
        let mut big_body = String::new();
        for i in 0..180 {
            big_body.push_str(&format!("let common_var_{i} = {i};\n"));
        }
        big_body.push_str(
            "// 支付结算核心对账入口\npub fn hello_world_payment() -> usize { unique_rare_needle_xyz() }\nfn unique_rare_needle_xyz() -> usize { 42 }\n",
        );
        fs::write(ws.join("src/billing.rs"), big_body).unwrap();
        // 超过 1 MiB 的大文件应被跳过并在覆盖提示中说明
        fs::write(ws.join("src/huge.rs"), "a".repeat(1024 * 1024 + 64)).unwrap();

        let mgr = CodeIndexManager::open(ws.canonicalize().unwrap(), state);
        let stats = mgr.refresh_incremental(true).unwrap();
        assert_eq!(stats.indexed_files, 1);
        assert_eq!(stats.skipped_oversized_files, 1);
        let cov = mgr.coverage_notice().expect("should report oversized skip");
        assert!(cov.contains("1 MiB"), "cov={cov}");

        // 1. 中文查询能正常命中而非报错空串
        let zh_hits = mgr.search_code("支付结算对账", None, 5).unwrap();
        assert!(!zh_hits.is_empty(), "中文查询应命中 billing.rs");
        assert_eq!(zh_hits[0].file, "src/billing.rs");

        // 2. 驼峰查下划线（HelloWorld -> hello_world_payment）
        let camel_syms = mgr.query_symbols("HelloWorld", None, None, 5).unwrap();
        assert!(
            camel_syms.iter().any(|s| s.name == "hello_world_payment"),
            "驼峰查询应匹配 snake_case 符号: {camel_syms:?}"
        );

        // 3. 大文件中只出现 1-2 次的低频词不被高频词挤掉
        let rare_hits = mgr.search_code("unique_rare_needle_xyz", None, 5).unwrap();
        assert!(!rare_hits.is_empty(), "低频唯一词必须保留在索引中");
        assert_eq!(rare_hits[0].file, "src/billing.rs");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hybrid_rrf_search_recalls_bilingual_concepts_and_pagerank_ranks_core_first() {
        let root = temp_dir("semantic-pagerank");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(ws.join("src")).unwrap();

        // 核心基础模块：被 4 个业务文件引用，但自身只有 2 个符号
        fs::write(
            ws.join("src/auth_token.rs"),
            r#"
pub struct JwtVerifier;
pub fn verify_oauth_token(token: &str) -> bool { !token.is_empty() }
"#,
        )
        .unwrap();

        // 4 个引用 auth_token 的上层模块
        for i in 1..=4 {
            fs::write(
                ws.join(format!("src/handler_{i}.rs")),
                format!(
                    "use crate::auth_token::verify_oauth_token;\npub fn handle_req_{i}(t: &str) -> bool {{ verify_oauth_token(t) }}\n"
                ),
            )
            .unwrap();
        }

        // 孤立文件：定义了很多符号，但无人引用
        let mut isolated = String::new();
        for i in 1..=12 {
            isolated.push_str(&format!("pub fn unused_widget_{i}() {{}}\n"));
        }
        fs::write(ws.join("src/isolated_widgets.rs"), isolated).unwrap();

        let mgr = CodeIndexManager::open(ws.canonicalize().unwrap(), state);
        mgr.refresh_incremental(true).unwrap();

        // 1. 中文概念查询“登录鉴权”应通过语义概念映射命中英文实现 `src/auth_token.rs`
        let sem_hits = mgr.search_semantic("登录鉴权", None, 5).unwrap();
        assert!(
            sem_hits.iter().any(|h| h.file == "src/auth_token.rs"),
            "中文概念查询应召回 auth_token.rs: {sem_hits:?}"
        );
        let hybrid_hits = mgr.search_code("登录鉴权", None, 5).unwrap();
        assert!(
            hybrid_hits.iter().any(|h| h.file == "src/auth_token.rs"),
            "RRF 混合检索应召回 auth_token.rs: {hybrid_hits:?}"
        );

        // 2. PageRank RepoMap：被 4 个文件引用的核心模块 `auth_token.rs` 应排在孤立多符号文件 `isolated_widgets.rs` 之前
        let map = mgr.repo_map(None, 10, 8).unwrap();
        let pos_core = map
            .find("src/auth_token.rs")
            .expect("repo_map 应包含 auth_token.rs");
        let pos_isolated = map
            .find("src/isolated_widgets.rs")
            .expect("repo_map 应包含 isolated_widgets.rs");
        assert!(
            pos_core < pos_isolated,
            "核心被引用模块应由 PageRank 排在孤立文件前:\n{map}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn large_repo_cold_refresh_and_first_search_are_fast_and_accurate() {
        let root = temp_dir("large-cold-bench");
        let ws = root.join("ws");
        let state = root.join("state");
        for dir_idx in 0..25 {
            let d = ws.join(format!("p{dir_idx}"));
            fs::create_dir_all(&d).unwrap();
            for i in 0..100 {
                let id = dir_idx * 100 + i;
                fs::write(
                    d.join(format!("m{id}.py")),
                    format!("def load_config_{id}(env):\n    return {{'id': {id}, 'env': env}}\n"),
                )
                .unwrap();
            }
        }

        let mgr = CodeIndexManager::open(ws.canonicalize().unwrap(), state);
        let t_refresh = Instant::now();
        let stats = mgr.refresh_incremental(true).unwrap();
        let refresh_ms = t_refresh.elapsed().as_millis();
        assert_eq!(stats.indexed_files, 2_500);

        let t_first = Instant::now();
        let hits = mgr.search_code("load_config_55", None, 5).unwrap();
        let first_search_ms = t_first.elapsed().as_millis();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].file, "p0/m55.py");

        let t_sym = Instant::now();
        let syms = mgr.query_symbols("load_config_55", None, None, 5).unwrap();
        let sym_ms = t_sym.elapsed().as_millis();
        assert_eq!(syms[0].file, "p0/m55.py");

        let t_second = Instant::now();
        let hits2 = mgr.search_code("load_config_1999", None, 5).unwrap();
        let second_uncached_ms = t_second.elapsed().as_millis();
        assert_eq!(hits2[0].file, "p19/m1999.py");

        eprintln!(
            "[bench 2500 files debug] refresh={refresh_ms}ms first_search={first_search_ms}ms uncached_search2={second_uncached_ms}ms sym_query={sym_ms}ms"
        );
        // 即使在未优化的 debug 模式下，倒排索引首次检索也应远低于 1 秒
        assert!(
            first_search_ms < 2_000,
            "first_search_ms={first_search_ms}ms 过慢"
        );
        assert!(
            second_uncached_ms < 500,
            "second_uncached_ms={second_uncached_ms}ms 过慢"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn query_symbols_fast_path_also_recalls_compound_substring_symbols() {
        let root = temp_dir("sym-substring");
        let ws = root.join("ws");
        let state = root.join("state");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::write(
            ws.join("src/a.rs"),
            "pub fn load_config() {}\npub fn myconfigloader() {}\npub fn ab() {}\npub fn abstract_handler() {}\n",
        )
        .unwrap();

        let mgr = CodeIndexManager::open(ws.canonicalize().unwrap(), state);
        mgr.refresh_incremental(true).unwrap();

        let hits = mgr.query_symbols("config", None, None, 10).unwrap();
        let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        assert!(
            names.contains(&"load_config"),
            "应命中精确分词符号 load_config，实际: {names:?}"
        );
        assert!(
            names.contains(&"myconfigloader"),
            "精确分词命中不足 limit 时也应通过 3-gram 召回子串符号 myconfigloader，实际: {names:?}"
        );

        // 纯局部前缀（零精确词命中）也应经由 3-gram 快路径召回
        let partial = mgr.query_symbols("myconf", None, None, 10).unwrap();
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].name, "myconfigloader");

        // 2 字符短前缀在存在精确命中 `ab` 时，也不能漏掉 `abstract_handler`
        let short_hits = mgr.query_symbols("ab", None, None, 10).unwrap();
        let short_names: Vec<&str> = short_hits.iter().map(|h| h.name.as_str()).collect();
        assert!(
            short_names.contains(&"ab") && short_names.contains(&"abstract_handler"),
            "2 字符前缀应同时命中 ab 与 abstract_handler，实际: {short_names:?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    /// 20,050 文件同规模基准测试（对齐 agent-reliability-review.md 复现规模，默认 ignore 避免拖慢日常单测，可用 `--ignored` 实测）。
    #[test]
    #[ignore]
    fn bench_20050_files_cold_refresh_and_first_search() {
        let root = temp_dir("bench-20050");
        let ws = root.join("ws");
        let state = root.join("state");
        for dir_idx in 0..200 {
            let d = ws.join(format!("p{dir_idx}"));
            fs::create_dir_all(&d).unwrap();
            for i in 0..100 {
                let id = dir_idx * 100 + i;
                fs::write(
                    d.join(format!("m{id}.py")),
                    format!("def load_config_{id}(env):\n    return {id}\n"),
                )
                .unwrap();
            }
        }
        let extra = ws.join("p200");
        fs::create_dir_all(&extra).unwrap();
        for i in 0..50 {
            let id = 20_000 + i;
            fs::write(
                extra.join(format!("m{id}.py")),
                format!("def load_config_{id}(env):\n    return {id}\n"),
            )
            .unwrap();
        }

        let mgr = CodeIndexManager::open(ws.canonicalize().unwrap(), state);
        let t_refresh = Instant::now();
        let stats = mgr.refresh_incremental(true).unwrap();
        let refresh_ms = t_refresh.elapsed().as_millis();
        assert_eq!(stats.indexed_files, 20_000);
        assert!(stats.hit_file_limit);

        let t_first = Instant::now();
        let hits = mgr.search_code("load_config_55", None, 5).unwrap();
        let first_search_ms = t_first.elapsed().as_millis();
        assert_eq!(hits[0].file, "p0/m55.py");

        let t_repeat = Instant::now();
        let hits_r = mgr.search_code("load_config_55", None, 5).unwrap();
        let repeat_ms = t_repeat.elapsed().as_millis();
        assert_eq!(hits_r[0].file, "p0/m55.py");

        let t_uncached = Instant::now();
        let hits_u = mgr.search_code("load_config_9876", None, 5).unwrap();
        let uncached_ms = t_uncached.elapsed().as_millis();
        assert_eq!(hits_u[0].file, "p98/m9876.py");

        eprintln!(
            "[BENCH 20,050 files] refresh={refresh_ms}ms first_search={first_search_ms}ms uncached_new_query={uncached_ms}ms repeat_cached={repeat_ms}ms"
        );
        let _ = fs::remove_dir_all(root);
    }
}
