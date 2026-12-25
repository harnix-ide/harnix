use std::collections::HashMap;
use std::ops::Range;

struct LineEdit {
    old: Range<usize>,
    new: Range<usize>,
}

// 用 Myers 找最短编辑路径，只记每条路径走到哪、经过的最长连续相同行从哪开始。
// 在这段相同行上切开，左右就能分别比较，无需保留整张路径表。
fn matching_line(old: &[&str], new: &[&str]) -> Option<(usize, usize)> {
    #[derive(Clone, Copy, Default)]
    struct Path {
        x: usize,
        longest: usize,
        anchor: Option<(usize, usize)>,
    }

    // 限制每段的搜索开销。改动太多时改用行频率选切分点。
    const MAX_EDITS: usize = 64;
    let mut paths = [Path::default(); MAX_EDITS + 1];
    if old.len().abs_diff(new.len()) <= MAX_EDITS {
        for d in 0..=MAX_EDITS.min(old.len() + new.len()) {
            // 倒序更新，让 paths[removed - 1] 仍是上一步的结果。
            for removed in (d.saturating_sub(new.len())..=d.min(old.len())).rev() {
                let mut path = paths[removed];
                if removed > 0 && (removed == d || paths[removed - 1].x >= path.x) {
                    path = paths[removed - 1];
                    path.x += 1;
                }
                let i = path.x;
                let j = i + (d - removed) - removed;
                let mut y = j;
                while path.x < old.len() && y < new.len() && old[path.x] == new[y] {
                    path.x += 1;
                    y += 1;
                }
                if path.x - i > path.longest {
                    path.longest = path.x - i;
                    path.anchor = Some((i, j));
                }
                if path.x == old.len() && y == new.len() {
                    // 重复行有多种最短改法时，优先原位替换，避免一头插入、
                    // 另一头删除，导致合并后中间的修改跟着错位。
                    if old.len() == new.len()
                        && path.anchor.is_some_and(|(i, j)| i != j)
                        && let Some(k) = aligned_match(old, new, d)
                    {
                        return Some((k, k));
                    }
                    return path.anchor;
                }
                paths[removed] = path;
            }
        }
    }
    rare_matching_line(old, new)
}

fn aligned_match(old: &[&str], new: &[&str], distance: usize) -> Option<usize> {
    let mut equal = None;
    let mut cost = 0;
    for (i, (a, b)) in old.iter().zip(new).enumerate() {
        if a == b {
            equal = Some(i);
        } else {
            cost += 2;
            if cost > distance {
                return None;
            }
        }
    }
    equal
}

// 密集修改时，选两边都有且出现次数最少的行。若有重复，分别取它在两边
// 出现的中间位置，这样即使文件开头插了很多行也能对齐。
fn rare_matching_line(old: &[&str], new: &[&str]) -> Option<(usize, usize)> {
    let mut counts = HashMap::new();
    let mid = old.len() / 2;
    for (i, &line) in old.iter().enumerate() {
        let (left, _, pos) = counts.entry(line).or_insert((0usize, 0usize, i));
        *left += 1;
        if i.abs_diff(mid) < pos.abs_diff(mid) {
            *pos = i;
        }
    }
    for line in new {
        if let Some((_, right, _)) = counts.get_mut(line) {
            *right += 1;
        }
    }
    let (line, (left, right, _)) = counts
        .into_iter()
        .filter(|(_, (_, right, _))| *right > 0)
        .min_by_key(|&(_, (left, right, i))| (left + right, mid.abs_diff(i), i))?;
    let middle = |lines: &[&str], count: usize| {
        lines
            .iter()
            .enumerate()
            .filter(|(_, s)| **s == line)
            .nth(count / 2)
            .map(|(i, _)| i)
    };
    Some((middle(old, left)?, middle(new, right)?))
}

fn compute_line_edits(old: &[&str], new: &[&str]) -> Vec<LineEdit> {
    let mut edits = Vec::new();
    let mut pending = vec![LineEdit {
        old: 0..old.len(),
        new: 0..new.len(),
    }];
    while let Some(mut part) = pending.pop() {
        let a = &old[part.old.clone()];
        let b = &new[part.new.clone()];
        let prefix = a.iter().zip(b).take_while(|(l, r)| l == r).count();
        let suffix = a[prefix..]
            .iter()
            .rev()
            .zip(b[prefix..].iter().rev())
            .take_while(|(l, r)| l == r)
            .count();
        part.old.start += prefix;
        part.new.start += prefix;
        part.old.end -= suffix;
        part.new.end -= suffix;
        let a = &old[part.old.clone()];
        let b = &new[part.new.clone()];
        if a.is_empty() && b.is_empty() {
            continue;
        }
        if a.is_empty() || b.is_empty() {
            edits.push(part);
        } else if let Some((i, j)) = matching_line(a, b) {
            let (i, j) = (part.old.start + i, part.new.start + j);
            // 右边先入栈，得到的改动就按原文顺序排列。
            pending.push(LineEdit {
                old: i + 1..part.old.end,
                new: j + 1..part.new.end,
            });
            pending.push(LineEdit {
                old: part.old.start..i,
                new: part.new.start..j,
            });
        } else {
            // 两段连一行相同的内容都没有。
            edits.push(part);
        }
    }
    edits
}

fn push_lines(out: &mut String, kind: char, lines: &[&str]) {
    for line in lines {
        out.push(kind);
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
}

pub(super) fn build_simple_unified_diff(rel_path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<_> = old.split_inclusive('\n').collect();
    let b: Vec<_> = new.split_inclusive('\n').collect();
    let edits = compute_line_edits(&a, &b);
    // 文件名里的换行不能让后面的文字被当成差异块头。
    let mut out = if rel_path.contains(char::is_control) {
        let old_path = format!("a/{rel_path}");
        let new_path = format!("b/{rel_path}");
        format!("--- {old_path:?}\n+++ {new_path:?}\n")
    } else {
        format!("--- a/{rel_path}\n+++ b/{rel_path}\n")
    };
    // 每块前后各带三行上下文。两块上下文连在一起就合成一块。
    for hunk in edits.chunk_by(|left, right| right.old.start - left.old.end <= 6) {
        let first = &hunk[0];
        let last = &hunk[hunk.len() - 1];
        let before = first.old.start.min(3);
        let after = (a.len() - last.old.end).min(3);
        let old_start = first.old.start - before;
        let new_start = first.new.start - before;
        let old_count = last.old.end + after - old_start;
        let new_count = last.new.end + after - new_start;
        let old_hdr = old_start + usize::from(old_count > 0);
        let new_hdr = new_start + usize::from(new_count > 0);
        out.push_str(&format!(
            "@@ -{old_hdr},{old_count} +{new_hdr},{new_count} @@\n"
        ));
        let mut cursor = old_start;
        for edit in hunk {
            push_lines(&mut out, ' ', &a[cursor..edit.old.start]);
            push_lines(&mut out, '-', &a[edit.old.clone()]);
            push_lines(&mut out, '+', &b[edit.new.clone()]);
            cursor = edit.old.end;
        }
        push_lines(&mut out, ' ', &a[cursor..cursor + after]);
    }
    out
}

/// 三方合并保留 CRLF 与末行换行。不同的改动若重叠或相邻，返回冲突位置。
pub fn three_way_merge_text(base: &str, ours: &str, theirs: &str) -> Result<String, Vec<String>> {
    if ours == theirs || base == theirs {
        return Ok(ours.to_string());
    }
    if base == ours {
        return Ok(theirs.to_string());
    }
    let base_lines: Vec<_> = base.split_inclusive('\n').collect();
    let ours_lines: Vec<_> = ours.split_inclusive('\n').collect();
    let theirs_lines: Vec<_> = theirs.split_inclusive('\n').collect();
    let mut edits = Vec::new();
    for lines in [&ours_lines, &theirs_lines] {
        for edit in compute_line_edits(&base_lines, lines) {
            edits.push((edit.old, &lines[edit.new]));
        }
    }
    edits.sort_by_key(|(range, _)| range.start);
    edits.dedup();
    let mut conflicts = Vec::new();
    for pair in edits.windows(2) {
        let (a, b) = (&pair[0].0, &pair[1].0);
        if a.end >= b.start {
            let s = a.start + 1;
            let e = a.end.max(b.end).max(s);
            conflicts.push(format!("第 {s}-{e} 行与当前磁盘修改冲突"));
        }
    }
    if !conflicts.is_empty() {
        return Err(conflicts);
    }
    let mut out = String::with_capacity(ours.len().max(theirs.len()));
    let mut cursor = 0;
    for (range, replacement) in edits {
        out.extend(base_lines[cursor..range.start].iter().copied());
        out.extend(replacement.iter().copied());
        cursor = range.end;
    }
    out.extend(base_lines[cursor..].iter().copied());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::apply_selected_hunks;
    use super::*;

    #[test]
    fn distant_changes_in_large_files_stay_separate() {
        let base = (1..=1415)
            .map(|i| format!("line {i}\n"))
            .collect::<String>();
        let ours = base.replace("line 708\n", "middle\n");
        let theirs = base
            .replace("line 1\n", "head\n")
            .replace("line 1415\n", "tail\n");
        let expected = theirs.replace("line 708\n", "middle\n");
        assert_eq!(
            three_way_merge_text(&base, &ours, &theirs).unwrap(),
            expected
        );
        let diff = build_simple_unified_diff("big.txt", &base, &theirs);
        assert_eq!(diff.matches("@@ ").count(), 2);
        assert_eq!(diff.lines().count(), 14);
        assert_eq!(
            apply_selected_hunks(&base, &diff, &[1]).unwrap(),
            base.replace("line 1415\n", "tail\n")
        );
        let conflict = theirs.replace("line 708\n", "also middle\n");
        let errors = three_way_merge_text(&base, &ours, &conflict).unwrap_err();
        assert_eq!(errors, ["第 708-708 行与当前磁盘修改冲突"]);
    }

    #[test]
    fn repeated_lines_with_shifted_hunks_keep_crlf_and_missing_final_newline() {
        let part = "same\r\n".repeat(4_000);
        let base = format!("head\r\n{part}middle\r\n{part}tail");
        let ours = format!("head\r\n{part}new middle\r\n{part}tail");
        let theirs = format!("extra\r\nhead\r\n{part}middle\r\n{part}new tail");
        let diff = build_simple_unified_diff("repeat.txt", &base, &theirs);
        assert_eq!(diff.matches("@@ ").count(), 2);
        assert_eq!(apply_selected_hunks(&base, &diff, &[0, 1]).unwrap(), theirs);
        assert_eq!(
            apply_selected_hunks(&base, &diff, &[1]).unwrap(),
            format!("head\r\n{part}middle\r\n{part}new tail")
        );
        assert_eq!(
            three_way_merge_text(&base, &ours, &theirs).unwrap(),
            format!("extra\r\nhead\r\n{part}new middle\r\n{part}new tail")
        );
    }

    #[test]
    fn inserting_before_a_long_run_of_identical_lines_does_not_drop_lines() {
        let repeated = "same\n".repeat(2_000);
        let base = format!("head\n{repeated}tail\n");
        for count in [2, 100] {
            let inserted = "extra\n".repeat(count);
            let theirs = format!("{inserted}head\n{repeated}new tail\n");
            let diff = build_simple_unified_diff("repeat.txt", &base, &theirs);
            assert_eq!(diff.matches("@@ ").count(), 2);
            let first = apply_selected_hunks(&base, &diff, &[0]).unwrap();
            assert_eq!(first.lines().count(), 2_002 + count);
            assert_eq!(first, format!("{inserted}{base}"));
        }
    }

    #[test]
    fn changing_both_ends_of_a_repeated_run_keeps_the_middle_edit_in_place() {
        let base = "same\n".repeat(2_001);
        let ours = format!(
            "{}middle\n{}",
            "same\n".repeat(1_000),
            "same\n".repeat(1_000)
        );
        let theirs = format!("head\n{}tail\n", "same\n".repeat(1_999));
        let merged = three_way_merge_text(&base, &ours, &theirs).unwrap();
        assert_eq!(
            merged.lines().position(|line| line == "middle"),
            Some(1_000)
        );
        let diff = build_simple_unified_diff("repeat.txt", &base, &theirs);
        let first = apply_selected_hunks(&base, &diff, &[0]).unwrap();
        assert_eq!(first, format!("head\n{}", "same\n".repeat(2_000)));
    }

    #[test]
    fn multiline_path_stays_in_the_file_header() {
        let diff = build_simple_unified_diff("目录/文 件\n@@ test.txt", "old", "new");
        assert_eq!(
            diff.lines().filter(|line| line.starts_with("@@ ")).count(),
            1
        );
        assert_eq!(apply_selected_hunks("old", &diff, &[0]).unwrap(), "new");
    }
}
