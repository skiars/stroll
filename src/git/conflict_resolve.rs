use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::Path,
    time::{Duration, Instant},
};

use gpui_component::highlighter::LanguageRegistry;
use similar::{DiffOp, DiffTag, TextDiff};
use tree_sitter::{Node, Parser};

const ALIGNMENT_BUDGET: Duration = Duration::from_millis(100);
const MAX_ALIGNMENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_ALIGNMENT_LINES: usize = 50_000;

/// A parsed Git conflict block inside a file buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedConflict {
    /// 0-based index of this valid conflict in document order.
    pub index: usize,
    /// Full UTF-8 byte range from the start of `<<<<<<<` through the end of `>>>>>>>`
    /// (including its trailing newline if present).
    pub byte_range: Range<usize>,
    /// 0-based line indices covering the full conflict block including markers.
    pub line_range: Range<usize>,
    /// 0-based line index of the opening `<<<<<<<` marker.
    pub opening_line: usize,
    /// 0-based line index of the `|||||||` diff3 base marker, if present.
    pub base_marker_line: Option<usize>,
    /// 0-based line index of the `=======` separator marker.
    pub separator_line: usize,
    /// 0-based line index of the closing `>>>>>>>` marker.
    pub closing_line: usize,
    /// 0-based line indices strictly between `<<<<<<<` and `|||||||`/`=======`.
    pub ours_lines: Range<usize>,
    /// 0-based line indices strictly between `|||||||` and `=======`, if present.
    pub base_lines: Option<Range<usize>>,
    /// 0-based line indices strictly between `=======` and `>>>>>>>`.
    pub theirs_lines: Range<usize>,
    /// UTF-8 byte range of the `ours` section in the source text.
    pub ours_byte_range: Range<usize>,
    /// UTF-8 byte range of the `base` section in the source text, if present.
    pub base_byte_range: Option<Range<usize>>,
    /// UTF-8 byte range of the `theirs` section in the source text.
    pub theirs_byte_range: Range<usize>,
    /// Label text following `<<<<<<<` (trimmed).
    pub ours_label: String,
    /// Label text following `|||||||` (trimmed), if present.
    pub base_label: Option<String>,
    /// Label text following `>>>>>>>` (trimmed).
    pub theirs_label: String,
    /// Detected line ending (`"\r\n"` or `"\n"`).
    pub line_ending: &'static str,
}

/// Result of scanning text for Git conflict markers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConflictParseResult {
    /// Well-formed conflict blocks in document order.
    pub conflicts: Vec<ParsedConflict>,
    /// 0-based line indices of stray, unclosed, or nested conflict markers.
    pub malformed_marker_lines: Vec<usize>,
}

/// Deterministic auto-resolution strategy that produced an [`AutoResolution`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoResolveReason {
    /// Both sides are identical (exact or differing only in CRLF vs LF).
    IdenticalSides,
    /// Re-running 3-way line alignment against Base resolves non-conflicting sub-hunks.
    NonConflictingSubHunks,
    /// Relative to Base, one side only changed whitespace/EOL while the other made substantive edits.
    WhitespaceOnly,
    /// On matching lines, edits from Base to Ours and Theirs touch strictly disjoint token spans.
    SameLineTokenMerge,
    /// Both sides contain single-line import/use/include statements merged via 3-way set logic.
    ImportBlockMerge,
    /// Base is empty and both sides add syntactically complete, non-colliding top-level items.
    IndependentAdditions,
}

/// Proposed deterministic auto-resolution for a conflict block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoResolution {
    /// Replacement text for [`ParsedConflict::byte_range`].
    pub replacement: String,
    /// Rule that produced this resolution.
    pub reason: AutoResolveReason,
    /// `true` when all conflict markers are eliminated; `false` when narrowed to a smaller conflict.
    pub fully_resolved: bool,
}

/// Enriched 3-way analysis for a single [`ParsedConflict`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictAnalysisEntry {
    /// Matching [`ParsedConflict::index`].
    pub conflict_index: usize,
    /// Recovered common ancestor text (`Some("")` when Base is known empty, `None` when unknown).
    pub resolved_base_text: Option<String>,
    /// `(doc_line, line_relative_utf8_byte_range)` spans changed in `ours`.
    pub ours_inline_diffs: Vec<(usize, Range<usize>)>,
    /// `(doc_line, line_relative_utf8_byte_range)` spans changed in `theirs`.
    pub theirs_inline_diffs: Vec<(usize, Range<usize>)>,
    /// Deterministic Magic Wand suggestion, if available.
    pub auto_resolve: Option<AutoResolution>,
}

/// Resolution choice for one or all conflicts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Ours,
    Theirs,
    BothOursFirst,
    BothTheirsFirst,
    Auto,
}

/// Summary returned by [`resolve_all_conflicts_edits`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutoResolveSummary {
    pub resolved_count: usize,
    pub narrowed_count: usize,
    pub remaining_count: usize,
    pub reasons: Vec<AutoResolveReason>,
}

#[derive(Clone, Copy)]
struct LineSpan<'a> {
    start: usize,
    end: usize,
    content: &'a str,
    eol: &'static str,
}

fn split_lines(text: &str) -> Vec<LineSpan<'_>> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;

    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' {
            let (content_end, eol) = if index > start && bytes[index - 1] == b'\r' {
                (index - 1, "\r\n")
            } else {
                (index, "\n")
            };
            lines.push(LineSpan {
                start,
                end: index + 1,
                content: &text[start..content_end],
                eol,
            });
            start = index + 1;
        }
    }

    if start < bytes.len() {
        lines.push(LineSpan {
            start,
            end: bytes.len(),
            content: &text[start..],
            eol: "",
        });
    }

    lines
}

fn content_lines(text: &str) -> Vec<&str> {
    split_lines(text).into_iter().map(|l| l.content).collect()
}

fn line_range_bytes(lines: &[LineSpan<'_>], range: Range<usize>) -> Range<usize> {
    if range.start < range.end {
        lines[range.start].start..lines[range.end - 1].end
    } else {
        let offset = lines[range.start].start;
        offset..offset
    }
}

enum MarkerKind<'a> {
    Opening { len: usize, label: &'a str },
    Base { len: usize, label: &'a str },
    Separator { len: usize },
    Closing { len: usize, label: &'a str },
}

fn classify_marker_line(line: &str) -> Option<MarkerKind<'_>> {
    if line.starts_with("<<<<<<<") {
        let len = line.bytes().take_while(|&b| b == b'<').count();
        let rest = &line[len..];
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return Some(MarkerKind::Opening {
                len,
                label: rest.trim(),
            });
        }
    } else if line.starts_with("|||||||") {
        let len = line.bytes().take_while(|&b| b == b'|').count();
        let rest = &line[len..];
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return Some(MarkerKind::Base {
                len,
                label: rest.trim(),
            });
        }
    } else if line.starts_with("=======") {
        let len = line.bytes().take_while(|&b| b == b'=').count();
        if line[len..].trim().is_empty() {
            return Some(MarkerKind::Separator { len });
        }
    } else if line.starts_with(">>>>>>>") {
        let len = line.bytes().take_while(|&b| b == b'>').count();
        let rest = &line[len..];
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return Some(MarkerKind::Closing {
                len,
                label: rest.trim(),
            });
        }
    }
    None
}

enum OpenSection {
    Ours,
    Base,
    Theirs,
}

struct OpenConflict {
    opening_line: usize,
    marker_len: usize,
    ours_label: String,
    base_marker_line: Option<usize>,
    base_label: Option<String>,
    separator_line: Option<usize>,
    section: OpenSection,
    tainted: bool,
}

/// Scans `text` for well-formed 2-way or diff3/zdiff3 3-way conflict markers as well as
/// malformed/stray/unclosed/nested markers.
///
/// A standalone `=======` outside an open `<<<<<<<` block (such as a Markdown heading
/// underline) is intentionally not treated as a conflict marker.
pub fn parse_conflicts_in_text(text: &str) -> ConflictParseResult {
    let lines = split_lines(text);
    let mut result = ConflictParseResult::default();
    let mut stack: Vec<OpenConflict> = Vec::new();
    let file_eol = lines
        .iter()
        .find_map(|l| (!l.eol.is_empty()).then_some(l.eol))
        .unwrap_or("\n");

    for (line_idx, span) in lines.iter().enumerate() {
        let Some(marker) = classify_marker_line(span.content) else {
            continue;
        };

        match marker {
            MarkerKind::Opening { len, label } => {
                if let Some(top) = stack.last_mut() {
                    top.tainted = true;
                    result.malformed_marker_lines.push(line_idx);
                    stack.push(OpenConflict {
                        opening_line: line_idx,
                        marker_len: len,
                        ours_label: label.to_owned(),
                        base_marker_line: None,
                        base_label: None,
                        separator_line: None,
                        section: OpenSection::Ours,
                        tainted: true,
                    });
                } else {
                    stack.push(OpenConflict {
                        opening_line: line_idx,
                        marker_len: len,
                        ours_label: label.to_owned(),
                        base_marker_line: None,
                        base_label: None,
                        separator_line: None,
                        section: OpenSection::Ours,
                        tainted: false,
                    });
                }
            }
            MarkerKind::Base { len, label } => {
                if let Some(top) = stack.last_mut() {
                    if matches!(top.section, OpenSection::Ours) && len == top.marker_len {
                        top.base_marker_line = Some(line_idx);
                        top.base_label = Some(label.to_owned());
                        top.section = OpenSection::Base;
                    } else {
                        top.tainted = true;
                        result.malformed_marker_lines.push(line_idx);
                    }
                } else {
                    result.malformed_marker_lines.push(line_idx);
                }
            }
            MarkerKind::Separator { len } => {
                if let Some(top) = stack.last_mut() {
                    if matches!(top.section, OpenSection::Ours | OpenSection::Base)
                        && len == top.marker_len
                    {
                        top.separator_line = Some(line_idx);
                        top.section = OpenSection::Theirs;
                    } else {
                        top.tainted = true;
                        result.malformed_marker_lines.push(line_idx);
                    }
                }
                // Ignore standalone `=======` outside an open `<<<<<<<` block.
            }
            MarkerKind::Closing { len, label } => {
                if let Some(top) = stack.pop() {
                    if !top.tainted
                        && matches!(top.section, OpenSection::Theirs)
                        && len == top.marker_len
                        && let Some(separator_line) = top.separator_line
                    {
                        let ours_end = top.base_marker_line.unwrap_or(separator_line);
                        let ours_lines = (top.opening_line + 1)..ours_end;
                        let base_lines = top.base_marker_line.map(|b| (b + 1)..separator_line);
                        let theirs_lines = (separator_line + 1)..line_idx;
                        let line_ending = lines[top.opening_line..=line_idx]
                            .iter()
                            .find_map(|l| (!l.eol.is_empty()).then_some(l.eol))
                            .unwrap_or(file_eol);

                        let conflict = ParsedConflict {
                            index: result.conflicts.len(),
                            byte_range: lines[top.opening_line].start..lines[line_idx].end,
                            line_range: top.opening_line..(line_idx + 1),
                            opening_line: top.opening_line,
                            base_marker_line: top.base_marker_line,
                            separator_line,
                            closing_line: line_idx,
                            ours_byte_range: line_range_bytes(&lines, ours_lines.clone()),
                            base_byte_range: base_lines
                                .as_ref()
                                .map(|r| line_range_bytes(&lines, r.clone())),
                            theirs_byte_range: line_range_bytes(&lines, theirs_lines.clone()),
                            ours_lines,
                            base_lines,
                            theirs_lines,
                            ours_label: top.ours_label,
                            base_label: top.base_label,
                            theirs_label: label.to_owned(),
                            line_ending,
                        };
                        result.conflicts.push(conflict);
                    } else {
                        result.malformed_marker_lines.push(top.opening_line);
                        result.malformed_marker_lines.push(line_idx);
                    }
                } else {
                    result.malformed_marker_lines.push(line_idx);
                }
            }
        }
    }

    for unclosed in stack {
        result.malformed_marker_lines.push(unclosed.opening_line);
    }

    result.malformed_marker_lines.sort_unstable();
    result.malformed_marker_lines.dedup();
    result
}

/// Returns `true` if `text` contains any valid conflict blocks or malformed conflict markers.
#[cfg(test)]
pub fn has_any_conflict_markers(text: &str) -> bool {
    let parsed = parse_conflicts_in_text(text);
    !parsed.conflicts.is_empty() || !parsed.malformed_marker_lines.is_empty()
}

/// Analyzes all conflicts in `disk_text`, recovering Base text, computing inline token diffs,
/// and synthesizing deterministic Magic Wand auto-resolutions where safe.
#[cfg(test)]
pub fn analyze_conflicts(
    disk_text: &str,
    base_blob: Option<&str>,
    ours_blob: Option<&str>,
    theirs_blob: Option<&str>,
    path: &str,
) -> Vec<ConflictAnalysisEntry> {
    let parsed = parse_conflicts_in_text(disk_text);
    analyze_parsed_conflicts(
        disk_text,
        &parsed.conflicts,
        base_blob,
        ours_blob,
        theirs_blob,
        path,
    )
}

/// Same as [`analyze_conflicts`] when conflicts have already been parsed.
pub fn analyze_parsed_conflicts(
    disk_text: &str,
    conflicts: &[ParsedConflict],
    base_blob: Option<&str>,
    ours_blob: Option<&str>,
    theirs_blob: Option<&str>,
    path: &str,
) -> Vec<ConflictAnalysisEntry> {
    if conflicts.is_empty() {
        return Vec::new();
    }

    let disk_lines = content_lines(disk_text);
    let recovered_bases = recover_bases_for_conflicts(
        disk_text,
        &disk_lines,
        conflicts,
        base_blob,
        ours_blob,
        theirs_blob,
    );

    conflicts
        .iter()
        .enumerate()
        .map(|(idx, conflict)| {
            let resolved_base_text = recovered_bases[idx].clone();
            let ours_slice = &disk_lines[conflict.ours_lines.clone()];
            let theirs_slice = &disk_lines[conflict.theirs_lines.clone()];

            let (ours_inline_diffs, theirs_inline_diffs) = match resolved_base_text.as_deref() {
                Some(base_text) => {
                    let base_slice = content_lines(base_text);
                    (
                        compute_inline_diffs(&base_slice, ours_slice, conflict.ours_lines.start),
                        compute_inline_diffs(
                            &base_slice,
                            theirs_slice,
                            conflict.theirs_lines.start,
                        ),
                    )
                }
                None => (
                    compute_inline_diffs(theirs_slice, ours_slice, conflict.ours_lines.start),
                    compute_inline_diffs(ours_slice, theirs_slice, conflict.theirs_lines.start),
                ),
            };

            let closing_has_eol = disk_text[conflict.byte_range.clone()].ends_with('\n');
            let ours_text = &disk_text[conflict.ours_byte_range.clone()];
            let theirs_text = &disk_text[conflict.theirs_byte_range.clone()];

            let auto_resolve = compute_auto_resolution(
                conflict,
                ours_text,
                resolved_base_text.as_deref(),
                theirs_text,
                path,
                closing_has_eol,
            );

            ConflictAnalysisEntry {
                conflict_index: conflict.index,
                resolved_base_text,
                ours_inline_diffs,
                theirs_inline_diffs,
                auto_resolve,
            }
        })
        .collect()
}

fn recover_bases_for_conflicts(
    disk_text: &str,
    disk_lines: &[&str],
    conflicts: &[ParsedConflict],
    base_blob: Option<&str>,
    ours_blob: Option<&str>,
    theirs_blob: Option<&str>,
) -> Vec<Option<String>> {
    let mut results = vec![None; conflicts.len()];

    let mut need_alignment = false;
    for (i, conflict) in conflicts.iter().enumerate() {
        if let Some(base_range) = &conflict.base_byte_range {
            results[i] = Some(disk_text[base_range.clone()].to_string());
        } else if base_blob.is_none() && ours_blob.is_some() && theirs_blob.is_some() {
            // Stage 1 absent while both stage 2 and stage 3 exist (add/add conflict).
            results[i] = Some(String::new());
        } else if base_blob.is_some() {
            need_alignment = true;
        }
    }

    if !need_alignment {
        return results;
    }

    let Some(base_str) = base_blob else {
        return results;
    };

    if disk_text.len().max(base_str.len()) > MAX_ALIGNMENT_BYTES
        || disk_lines.len() > MAX_ALIGNMENT_LINES
    {
        return results;
    }

    let base_lines = content_lines(base_str);
    if base_lines.is_empty() {
        for (i, conflict) in conflicts.iter().enumerate() {
            if conflict.base_byte_range.is_none() {
                results[i] = Some(String::new());
            }
        }
        return results;
    }

    let ours_map = ours_blob.and_then(|ours_str| {
        recover_base_ranges_from_side(disk_lines, conflicts, &base_lines, ours_str, true)
    });
    let theirs_map = theirs_blob.and_then(|theirs_str| {
        recover_base_ranges_from_side(disk_lines, conflicts, &base_lines, theirs_str, false)
    });

    for (i, conflict) in conflicts.iter().enumerate() {
        if results[i].is_some() {
            continue;
        }
        let from_ours = ours_map.as_ref().and_then(|v| v[i].clone());
        let from_theirs = theirs_map.as_ref().and_then(|v| v[i].clone());
        let merged_range = match (from_ours, from_theirs) {
            (Some(r1), Some(r2)) => Some(r1.start.min(r2.start)..r1.end.max(r2.end)),
            (Some(r), None) | (None, Some(r)) => Some(r),
            (None, None) => None,
        };
        if let Some(range) = merged_range {
            results[i] = Some(join_lines(&base_lines[range], conflict.line_ending));
        }
    }

    results
}

fn recover_base_ranges_from_side<'a>(
    disk_lines: &[&'a str],
    conflicts: &[ParsedConflict],
    base_lines: &[&'a str],
    side_str: &'a str,
    use_ours: bool,
) -> Option<Vec<Option<Range<usize>>>> {
    let side_lines = content_lines(side_str);
    if side_lines.len() > MAX_ALIGNMENT_LINES {
        return None;
    }

    let mut disk_side_only = Vec::with_capacity(disk_lines.len());
    let mut conflict_ranges = Vec::with_capacity(conflicts.len());
    let mut cursor = 0;

    for conflict in conflicts {
        disk_side_only.extend_from_slice(&disk_lines[cursor..conflict.opening_line]);
        let start = disk_side_only.len();
        let section_range = if use_ours {
            conflict.ours_lines.clone()
        } else {
            conflict.theirs_lines.clone()
        };
        disk_side_only.extend_from_slice(&disk_lines[section_range]);
        let end = disk_side_only.len();
        conflict_ranges.push(start..end);
        cursor = conflict.closing_line + 1;
    }
    disk_side_only.extend_from_slice(&disk_lines[cursor..]);

    let deadline = Instant::now() + ALIGNMENT_BUDGET;
    let diff_disk_side = TextDiff::configure()
        .deadline(deadline)
        .diff_slices(&side_lines, &disk_side_only);
    let diff_base_side = TextDiff::configure()
        .deadline(deadline)
        .diff_slices(base_lines, &side_lines);

    if Instant::now() >= deadline {
        return None;
    }

    let disk_ops = diff_disk_side.ops();
    let base_ops = diff_base_side.ops();

    let mut out = Vec::with_capacity(conflicts.len());
    for disk_range in conflict_ranges {
        let side_range = map_new_range_to_old(disk_ops, &side_lines, &disk_side_only, disk_range);
        let base_range =
            side_range.and_then(|r| map_new_range_to_old(base_ops, base_lines, &side_lines, r));
        out.push(base_range);
    }
    Some(out)
}

/// Maps a slice range in `new` (`needle`) back to its corresponding range in `old` using diff ops.
fn map_new_range_to_old<T: PartialEq>(
    ops: &[DiffOp],
    old: &[T],
    new: &[T],
    needle: Range<usize>,
) -> Option<Range<usize>> {
    if ops.is_empty() {
        return (old.is_empty() && new.is_empty() && needle == (0..0)).then_some(0..0);
    }

    if needle.is_empty() {
        let pos = needle.start;
        for op in ops {
            let new_r = op.new_range();
            let old_r = op.old_range();
            if op.tag() == DiffTag::Delete && new_r.start == pos {
                return Some(old_r);
            }
            if op.tag() == DiffTag::Equal && pos >= new_r.start && pos <= new_r.end {
                let offset = pos - new_r.start;
                let mapped = old_r.start + offset;
                // Only commit at boundary if there isn't a Delete op immediately after at `pos`.
                if pos < new_r.end {
                    return Some(mapped..mapped);
                }
            }
            if matches!(op.tag(), DiffTag::Insert | DiffTag::Replace)
                && pos >= new_r.start
                && pos <= new_r.end
            {
                return Some(old_r);
            }
        }
        return Some(old.len()..old.len());
    }

    let mut old_start = None;
    let mut old_end = None;

    for op in ops {
        let new_r = op.new_range();
        let old_r = op.old_range();
        if new_r.is_empty() {
            continue;
        }
        if old_start.is_none() && needle.start >= new_r.start && needle.start < new_r.end {
            old_start = Some(if op.tag() == DiffTag::Equal {
                old_r.start + (needle.start - new_r.start)
            } else {
                old_r.start
            });
        }
        if needle.end > new_r.start && needle.end <= new_r.end {
            old_end = Some(if op.tag() == DiffTag::Equal {
                old_r.start + (needle.end - new_r.start)
            } else {
                old_r.end
            });
            break;
        }
    }

    match (old_start, old_end) {
        (Some(s), Some(e)) if s <= e => Some(s..e),
        _ => None,
    }
}

fn join_lines(lines: &[&str], eol: &str) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push_str(eol);
    }
    out
}

/// Tokenizes a line keeping identifier/number runs, whitespace runs, and individual punctuation separate.
fn tokenize_code_line(line: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut chars = line.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch.is_alphanumeric() || ch == '_' {
            let mut end = start + ch.len_utf8();
            while let Some(&(idx, next_ch)) = chars.peek() {
                if next_ch.is_alphanumeric() || next_ch == '_' {
                    end = idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(&line[start..end]);
        } else if ch.is_whitespace() {
            let mut end = start + ch.len_utf8();
            while let Some(&(idx, next_ch)) = chars.peek() {
                if next_ch.is_whitespace() {
                    end = idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(&line[start..end]);
        } else {
            tokens.push(&line[start..start + ch.len_utf8()]);
        }
    }
    tokens
}

fn compute_inline_diffs(
    reference_lines: &[&str],
    target_lines: &[&str],
    target_doc_line_start: usize,
) -> Vec<(usize, Range<usize>)> {
    let mut diffs = Vec::new();
    if target_lines.is_empty() {
        return diffs;
    }

    let diff = TextDiff::from_slices(reference_lines, target_lines);
    for op in diff.ops() {
        match op.tag() {
            DiffTag::Equal | DiffTag::Delete => {}
            DiffTag::Insert => {
                for idx in op.new_range() {
                    let line = target_lines[idx];
                    if !line.is_empty() {
                        diffs.push((target_doc_line_start + idx, 0..line.len()));
                    }
                }
            }
            DiffTag::Replace => {
                let old_r = op.old_range();
                let new_r = op.new_range();
                let paired = old_r.len().min(new_r.len());
                for offset in 0..paired {
                    let ref_line = reference_lines[old_r.start + offset];
                    let target_idx = new_r.start + offset;
                    let target_line = target_lines[target_idx];
                    collect_line_token_ranges(
                        ref_line,
                        target_line,
                        target_doc_line_start + target_idx,
                        &mut diffs,
                    );
                }
                for idx in (new_r.start + paired)..new_r.end {
                    let line = target_lines[idx];
                    if !line.is_empty() {
                        diffs.push((target_doc_line_start + idx, 0..line.len()));
                    }
                }
            }
        }
    }

    diffs
}

fn collect_line_token_ranges(
    ref_line: &str,
    target_line: &str,
    doc_line: usize,
    out: &mut Vec<(usize, Range<usize>)>,
) {
    let ref_tokens = tokenize_code_line(ref_line);
    let target_tokens = tokenize_code_line(target_line);
    let token_diff = TextDiff::from_slices(&ref_tokens, &target_tokens);

    let mut offsets = Vec::with_capacity(target_tokens.len() + 1);
    let mut byte_pos = 0;
    offsets.push(0);
    for tok in &target_tokens {
        byte_pos += tok.len();
        offsets.push(byte_pos);
    }

    let mut pending: Option<Range<usize>> = None;
    for op in token_diff.ops() {
        if op.tag() == DiffTag::Equal {
            continue;
        }
        let new_r = op.new_range();
        if new_r.is_empty() {
            continue;
        }
        let range = offsets[new_r.start]..offsets[new_r.end];
        if range.is_empty() {
            continue;
        }
        match &mut pending {
            Some(prev) if prev.end == range.start => prev.end = range.end,
            Some(prev) => {
                out.push((doc_line, prev.clone()));
                *prev = range;
            }
            None => pending = Some(range),
        }
    }
    if let Some(last) = pending {
        out.push((doc_line, last));
    }
}

fn compute_auto_resolution(
    conflict: &ParsedConflict,
    ours_text: &str,
    base_text: Option<&str>,
    theirs_text: &str,
    path: &str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    let eol = conflict.line_ending;

    // 1..5 Full-hunk deterministic rules take precedence so whole-block semantics (whitespace,
    // imports, independent additions, same-line tokens) are preserved and accurately labeled.
    if let Some(res) = try_single_hunk_auto_resolve(
        ours_text,
        base_text,
        theirs_text,
        path,
        eol,
        closing_has_eol,
    ) {
        return Some(res);
    }

    // 6. NonConflictingSubHunks (requires Base)
    if let Some(base) = base_text {
        return try_non_conflicting_sub_hunks(
            conflict,
            base,
            ours_text,
            theirs_text,
            path,
            closing_has_eol,
        );
    }

    None
}

fn try_single_hunk_auto_resolve(
    ours_text: &str,
    base_text: Option<&str>,
    theirs_text: &str,
    path: &str,
    eol: &'static str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    if let Some(res) = try_identical_sides(ours_text, theirs_text, eol, closing_has_eol) {
        return Some(res);
    }

    if let Some(base) = base_text {
        if let Some(res) =
            try_whitespace_only(base, ours_text, theirs_text, path, eol, closing_has_eol)
        {
            return Some(res);
        }

        if let Some(res) =
            try_import_block_merge(base, ours_text, theirs_text, path, eol, closing_has_eol)
        {
            return Some(res);
        }

        if base.trim().is_empty()
            && let Some(res) =
                try_independent_additions(ours_text, theirs_text, path, eol, closing_has_eol)
        {
            return Some(res);
        }

        if let Some(res) =
            try_same_line_token_merge(base, ours_text, theirs_text, path, eol, closing_has_eol)
        {
            return Some(res);
        }
    }

    None
}

fn normalize_eol(text: &str, target_eol: &str) -> String {
    let lines = content_lines(text);
    if lines.is_empty() {
        return String::new();
    }
    let mut out = join_lines(&lines, target_eol);
    if !text.ends_with('\n') && !text.ends_with('\r') {
        if out.ends_with(target_eol) {
            out.truncate(out.len() - target_eol.len());
        }
    }
    out
}

fn lines_equal_normalized(a: &str, b: &str) -> bool {
    let a_lines = content_lines(a);
    let b_lines = content_lines(b);
    a_lines == b_lines && a.ends_with('\n') == b.ends_with('\n')
}

fn finalize_replacement(mut replacement: String, closing_has_eol: bool) -> String {
    if !closing_has_eol {
        if replacement.ends_with("\r\n") {
            replacement.truncate(replacement.len() - 2);
        } else if replacement.ends_with('\n') {
            replacement.pop();
        }
    }
    replacement
}

fn try_identical_sides(
    ours_text: &str,
    theirs_text: &str,
    eol: &'static str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    if !lines_equal_normalized(ours_text, theirs_text) {
        return None;
    }
    let normalized = normalize_eol(ours_text, eol);
    Some(AutoResolution {
        replacement: finalize_replacement(normalized, closing_has_eol),
        reason: AutoResolveReason::IdenticalSides,
        fully_resolved: true,
    })
}

#[derive(Clone, Debug)]
struct LineHunk {
    base_range: Range<usize>,
    side_range: Range<usize>,
}

fn lines_are_paired(a: &str, b: &str) -> bool {
    let at = a.trim();
    let bt = b.trim();
    if at.is_empty() && bt.is_empty() {
        return true;
    }
    let a_tokens: HashSet<&str> = tokenize_code_line(at)
        .into_iter()
        .filter(|t| t.chars().any(|c| c.is_alphanumeric() || c == '_'))
        .collect();
    if tokenize_code_line(bt)
        .into_iter()
        .any(|t| a_tokens.contains(t))
    {
        return true;
    }
    TextDiff::from_chars(at, bt).ratio() >= 0.45
}

fn extract_edit_hunks(ops: &[DiffOp], old: &[&str], new: &[&str]) -> Vec<LineHunk> {
    let mut hunks = Vec::new();
    for op in ops {
        if op.tag() == DiffTag::Equal {
            continue;
        }
        let old_r = op.old_range();
        let new_r = op.new_range();
        if op.tag() == DiffTag::Replace && old_r.len() > 1 && old_r.len() == new_r.len() {
            let can_split = (0..old_r.len())
                .all(|k| lines_are_paired(old[old_r.start + k], new[new_r.start + k]));
            if can_split {
                for k in 0..old_r.len() {
                    hunks.push(LineHunk {
                        base_range: (old_r.start + k)..(old_r.start + k + 1),
                        side_range: (new_r.start + k)..(new_r.start + k + 1),
                    });
                }
                continue;
            }
        }
        hunks.push(LineHunk {
            base_range: old_r,
            side_range: new_r,
        });
    }
    hunks
}

fn ranges_conflict(a: &Range<usize>, b: &Range<usize>) -> bool {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => a.start == b.start,
        (true, false) => b.start <= a.start && a.start <= b.end,
        (false, true) => a.start <= b.start && b.start <= a.end,
        (false, false) => a.start < b.end && b.start < a.end,
    }
}

enum SubChunk<'a> {
    Clean(Vec<&'a str>),
    Conflict {
        base: Vec<&'a str>,
        ours: Vec<&'a str>,
        theirs: Vec<&'a str>,
    },
}

fn build_three_way_chunks<'a>(
    base: &[&'a str],
    ours: &[&'a str],
    theirs: &[&'a str],
) -> Vec<SubChunk<'a>> {
    let diff_ours = TextDiff::from_slices(base, ours);
    let diff_theirs = TextDiff::from_slices(base, theirs);
    let hunks_o = extract_edit_hunks(diff_ours.ops(), base, ours);
    let hunks_t = extract_edit_hunks(diff_theirs.ops(), base, theirs);

    let mut chunks = Vec::new();
    let mut b_pos = 0usize;
    let mut o_pos = 0usize;
    let mut t_pos = 0usize;
    let mut oi = 0usize;
    let mut ti = 0usize;

    while oi < hunks_o.len() || ti < hunks_t.len() {
        let next_o_start = hunks_o.get(oi).map_or(usize::MAX, |h| h.base_range.start);
        let next_t_start = hunks_t.get(ti).map_or(usize::MAX, |h| h.base_range.start);
        let next_start = next_o_start.min(next_t_start);

        if next_start > b_pos {
            let delta = next_start - b_pos;
            chunks.push(SubChunk::Clean(base[b_pos..next_start].to_vec()));
            b_pos = next_start;
            o_pos += delta;
            t_pos += delta;
        }

        // Check if only one side starts before the other conflicts with it.
        if oi < hunks_o.len()
            && (ti >= hunks_t.len()
                || !ranges_conflict(&hunks_o[oi].base_range, &hunks_t[ti].base_range)
                    && hunks_o[oi].base_range.end <= hunks_t[ti].base_range.start)
        {
            let h = &hunks_o[oi];
            let b_delta = h.base_range.end - b_pos;
            chunks.push(SubChunk::Clean(ours[h.side_range.clone()].to_vec()));
            b_pos = h.base_range.end;
            o_pos = h.side_range.end;
            t_pos += b_delta;
            oi += 1;
            continue;
        }

        if ti < hunks_t.len()
            && (oi >= hunks_o.len()
                || !ranges_conflict(&hunks_o[oi].base_range, &hunks_t[ti].base_range)
                    && hunks_t[ti].base_range.end <= hunks_o[oi].base_range.start)
        {
            let h = &hunks_t[ti];
            let b_delta = h.base_range.end - b_pos;
            chunks.push(SubChunk::Clean(theirs[h.side_range.clone()].to_vec()));
            b_pos = h.base_range.end;
            t_pos = h.side_range.end;
            o_pos += b_delta;
            ti += 1;
            continue;
        }

        // Overlapping conflict region: expand to include all transitively conflicting hunks.
        let conflict_b_start = b_pos;
        let conflict_o_start = o_pos;
        let conflict_t_start = t_pos;

        let mut conflict_b_end = hunks_o[oi].base_range.end.max(hunks_t[ti].base_range.end);
        let mut conflict_o_end = hunks_o[oi].side_range.end;
        let mut conflict_t_end = hunks_t[ti].side_range.end;
        oi += 1;
        ti += 1;

        loop {
            let mut extended = false;
            while oi < hunks_o.len()
                && ranges_conflict(&(conflict_b_start..conflict_b_end), &hunks_o[oi].base_range)
            {
                conflict_b_end = conflict_b_end.max(hunks_o[oi].base_range.end);
                conflict_o_end = conflict_o_end.max(hunks_o[oi].side_range.end);
                oi += 1;
                extended = true;
            }
            while ti < hunks_t.len()
                && ranges_conflict(&(conflict_b_start..conflict_b_end), &hunks_t[ti].base_range)
            {
                conflict_b_end = conflict_b_end.max(hunks_t[ti].base_range.end);
                conflict_t_end = conflict_t_end.max(hunks_t[ti].side_range.end);
                ti += 1;
                extended = true;
            }
            if !extended {
                break;
            }
        }

        // Sync side ends if one side ended earlier in base than `conflict_b_end`.
        let last_o_base_end = hunks_o[oi - 1].base_range.end;
        if last_o_base_end < conflict_b_end {
            conflict_o_end += conflict_b_end - last_o_base_end;
        }
        let last_t_base_end = hunks_t[ti - 1].base_range.end;
        if last_t_base_end < conflict_b_end {
            conflict_t_end += conflict_b_end - last_t_base_end;
        }

        let o_slice = &ours[conflict_o_start..conflict_o_end];
        let t_slice = &theirs[conflict_t_start..conflict_t_end];
        let b_slice = &base[conflict_b_start..conflict_b_end];

        // Trim identical prefix/suffix lines inside the conflicting chunk (zealous refinement).
        let mut prefix = 0;
        while prefix < o_slice.len() && prefix < t_slice.len() && o_slice[prefix] == t_slice[prefix]
        {
            prefix += 1;
        }
        if prefix > 0 {
            chunks.push(SubChunk::Clean(o_slice[..prefix].to_vec()));
        }

        let mut suffix = 0;
        while suffix + prefix < o_slice.len()
            && suffix + prefix < t_slice.len()
            && o_slice[o_slice.len() - 1 - suffix] == t_slice[t_slice.len() - 1 - suffix]
        {
            suffix += 1;
        }

        let rem_o = &o_slice[prefix..(o_slice.len() - suffix)];
        let rem_t = &t_slice[prefix..(t_slice.len() - suffix)];
        if !(rem_o.is_empty() && rem_t.is_empty()) {
            let b_rem_start = prefix.min(b_slice.len());
            let b_rem_end = b_slice.len().saturating_sub(suffix).max(b_rem_start);
            chunks.push(SubChunk::Conflict {
                base: b_slice[b_rem_start..b_rem_end].to_vec(),
                ours: rem_o.to_vec(),
                theirs: rem_t.to_vec(),
            });
        }

        if suffix > 0 {
            chunks.push(SubChunk::Clean(
                o_slice[(o_slice.len() - suffix)..].to_vec(),
            ));
        }

        b_pos = conflict_b_end;
        o_pos = conflict_o_end;
        t_pos = conflict_t_end;
    }

    if b_pos < base.len() {
        chunks.push(SubChunk::Clean(base[b_pos..].to_vec()));
    }

    chunks
}

fn format_marker_line(marker: &str, label: &str, eol: &str, out: &mut String) {
    out.push_str(marker);
    if !label.is_empty() {
        out.push(' ');
        out.push_str(label);
    }
    out.push_str(eol);
}

fn try_non_conflicting_sub_hunks(
    conflict: &ParsedConflict,
    base_text: &str,
    ours_text: &str,
    theirs_text: &str,
    path: &str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    let base_lines = content_lines(base_text);
    if base_lines.is_empty() {
        return None;
    }
    let ours_lines = content_lines(ours_text);
    let theirs_lines = content_lines(theirs_text);

    let chunks = build_three_way_chunks(&base_lines, &ours_lines, &theirs_lines);
    let eol = conflict.line_ending;

    let had_clean = chunks
        .iter()
        .any(|c| matches!(c, SubChunk::Clean(lines) if !lines.is_empty()));
    let conflict_chunk_count = chunks
        .iter()
        .filter(|c| matches!(c, SubChunk::Conflict { .. }))
        .count();

    if conflict_chunk_count == 1 && !had_clean {
        return None;
    }

    // All chunks were Clean!
    if conflict_chunk_count == 0 {
        let mut out = String::new();
        for chunk in chunks {
            if let SubChunk::Clean(lines) = chunk {
                out.push_str(&join_lines(&lines, eol));
            }
        }
        return Some(AutoResolution {
            replacement: finalize_replacement(out, closing_has_eol),
            reason: AutoResolveReason::NonConflictingSubHunks,
            fully_resolved: true,
        });
    }

    enum UpgradedChunk {
        Clean(Vec<String>),
        Conflict {
            base: Vec<String>,
            ours: Vec<String>,
            theirs: Vec<String>,
        },
    }

    // When there are clean chunks AND remaining conflict chunks, check if each remaining conflict
    // chunk can itself be resolved deterministically.
    let mut upgraded: Vec<UpgradedChunk> = Vec::with_capacity(chunks.len());
    let mut resolved_any_conflict_chunk = false;
    for chunk in chunks {
        match chunk {
            SubChunk::Clean(lines) => {
                upgraded.push(UpgradedChunk::Clean(
                    lines.into_iter().map(str::to_owned).collect(),
                ));
            }
            SubChunk::Conflict { base, ours, theirs } => {
                let b_str = join_lines(&base, eol);
                let o_str = join_lines(&ours, eol);
                let t_str = join_lines(&theirs, eol);
                if let Some(sub_res) =
                    try_single_hunk_auto_resolve(&o_str, Some(&b_str), &t_str, path, eol, true)
                {
                    resolved_any_conflict_chunk = true;
                    upgraded.push(UpgradedChunk::Clean(
                        content_lines(&sub_res.replacement)
                            .into_iter()
                            .map(str::to_owned)
                            .collect(),
                    ));
                } else {
                    upgraded.push(UpgradedChunk::Conflict {
                        base: base.into_iter().map(str::to_owned).collect(),
                        ours: ours.into_iter().map(str::to_owned).collect(),
                        theirs: theirs.into_iter().map(str::to_owned).collect(),
                    });
                }
            }
        }
    }

    let remaining = upgraded
        .iter()
        .filter(|item| matches!(item, UpgradedChunk::Conflict { .. }))
        .count();
    if !had_clean && !resolved_any_conflict_chunk {
        return None;
    }

    let mut out = String::new();
    for item in upgraded {
        match item {
            UpgradedChunk::Clean(lines) => {
                for line in lines {
                    out.push_str(&line);
                    out.push_str(eol);
                }
            }
            UpgradedChunk::Conflict { base, ours, theirs } => {
                format_marker_line("<<<<<<<", &conflict.ours_label, eol, &mut out);
                for line in ours {
                    out.push_str(&line);
                    out.push_str(eol);
                }
                if conflict.base_marker_line.is_some() {
                    format_marker_line(
                        "|||||||",
                        conflict.base_label.as_deref().unwrap_or(""),
                        eol,
                        &mut out,
                    );
                    for line in base {
                        out.push_str(&line);
                        out.push_str(eol);
                    }
                }
                out.push_str("=======");
                out.push_str(eol);
                for line in theirs {
                    out.push_str(&line);
                    out.push_str(eol);
                }
                format_marker_line(">>>>>>>", &conflict.theirs_label, eol, &mut out);
            }
        }
    }

    Some(AutoResolution {
        replacement: finalize_replacement(out, closing_has_eol),
        reason: AutoResolveReason::NonConflictingSubHunks,
        fully_resolved: remaining == 0,
    })
}

fn is_indentation_sensitive(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    matches!(
        ext.as_deref(),
        Some("py" | "pyi" | "yaml" | "yml" | "coffee" | "haml" | "pug" | "sass")
    )
}

/// Tokenizes a single line for whitespace-insensitivity checks while preserving string literals
/// verbatim so `"a b"` does not compare equal to `"a  b"`.
fn non_whitespace_tokens_preserving_quotes(line: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let ch = line[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        if ch == '"' || ch == '\'' {
            let quote = ch;
            let start = i;
            i += ch.len_utf8();
            let mut escaped = false;
            while i < bytes.len() {
                let c = line[i..].chars().next().unwrap();
                i += c.len_utf8();
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == quote {
                    break;
                }
            }
            tokens.push(&line[start..i]);
            continue;
        }
        if ch.is_alphanumeric() || ch == '_' {
            let start = i;
            i += ch.len_utf8();
            while i < bytes.len() {
                let c = line[i..].chars().next().unwrap();
                if c.is_alphanumeric() || c == '_' {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(&line[start..i]);
        } else {
            let start = i;
            i += ch.len_utf8();
            tokens.push(&line[start..i]);
        }
    }
    tokens
}

fn is_whitespace_only_change(base: &str, side: &str, path: &str) -> bool {
    let base_lines = content_lines(base);
    let side_lines = content_lines(side);

    if is_indentation_sensitive(path) {
        let base_sig: Vec<(&str, Vec<&str>)> = base_lines
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let indent_len = l.len() - l.trim_start().len();
                (&l[..indent_len], non_whitespace_tokens_preserving_quotes(l))
            })
            .collect();
        let side_sig: Vec<(&str, Vec<&str>)> = side_lines
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let indent_len = l.len() - l.trim_start().len();
                (&l[..indent_len], non_whitespace_tokens_preserving_quotes(l))
            })
            .collect();
        base_sig == side_sig
    } else {
        let base_tokens: Vec<&str> = base_lines
            .into_iter()
            .flat_map(non_whitespace_tokens_preserving_quotes)
            .collect();
        let side_tokens: Vec<&str> = side_lines
            .into_iter()
            .flat_map(non_whitespace_tokens_preserving_quotes)
            .collect();
        base_tokens == side_tokens
    }
}

fn try_whitespace_only(
    base_text: &str,
    ours_text: &str,
    theirs_text: &str,
    path: &str,
    eol: &'static str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    let ours_ws = is_whitespace_only_change(base_text, ours_text, path);
    let theirs_ws = is_whitespace_only_change(base_text, theirs_text, path);

    let winner = match (ours_ws, theirs_ws) {
        (true, false) => theirs_text,
        (false, true) => ours_text,
        _ => return None,
    };

    Some(AutoResolution {
        replacement: finalize_replacement(normalize_eol(winner, eol), closing_has_eol),
        reason: AutoResolveReason::WhitespaceOnly,
        fully_resolved: true,
    })
}

struct TokenEdit<'a> {
    base_range: Range<usize>,
    replacement: &'a [&'a str],
    from_ours: bool,
}

fn token_edits_conflict(a: &Range<usize>, b: &Range<usize>) -> bool {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => a.start == b.start,
        (true, false) => b.start <= a.start && a.start <= b.end,
        (false, true) => a.start <= b.start && b.start <= a.end,
        // Require at least one unchanged token separating non-empty edits on the same line.
        (false, false) => a.start <= b.end && b.start <= a.end,
    }
}

fn edit_touches_leading_indent(edit: &TokenEdit<'_>, base_tokens: &[&str]) -> bool {
    if edit.base_range.start > 0 {
        return false;
    }
    let old_starts_ws = base_tokens
        .first()
        .is_some_and(|t| t.chars().all(char::is_whitespace));
    let new_starts_ws = edit
        .replacement
        .first()
        .is_some_and(|t| t.chars().all(char::is_whitespace));
    old_starts_ws || new_starts_ws
}

fn merge_single_line_tokens(
    base_line: &str,
    ours_line: &str,
    theirs_line: &str,
    indent_sensitive: bool,
) -> Option<String> {
    if ours_line == theirs_line {
        return Some(ours_line.to_owned());
    }
    if ours_line == base_line {
        return Some(theirs_line.to_owned());
    }
    if theirs_line == base_line {
        return Some(ours_line.to_owned());
    }

    let base_tokens = tokenize_code_line(base_line);
    let ours_tokens = tokenize_code_line(ours_line);
    let theirs_tokens = tokenize_code_line(theirs_line);

    let diff_ours = TextDiff::from_slices(&base_tokens, &ours_tokens);
    let diff_theirs = TextDiff::from_slices(&base_tokens, &theirs_tokens);

    let ours_edits: Vec<TokenEdit<'_>> = diff_ours
        .ops()
        .iter()
        .filter(|op| op.tag() != DiffTag::Equal)
        .map(|op| TokenEdit {
            base_range: op.old_range(),
            replacement: &ours_tokens[op.new_range()],
            from_ours: true,
        })
        .collect();

    let theirs_edits: Vec<TokenEdit<'_>> = diff_theirs
        .ops()
        .iter()
        .filter(|op| op.tag() != DiffTag::Equal)
        .map(|op| TokenEdit {
            base_range: op.old_range(),
            replacement: &theirs_tokens[op.new_range()],
            from_ours: false,
        })
        .collect();

    if ours_edits.is_empty() || theirs_edits.is_empty() {
        return None;
    }

    if indent_sensitive
        && (ours_edits
            .iter()
            .any(|e| edit_touches_leading_indent(e, &base_tokens))
            || theirs_edits
                .iter()
                .any(|e| edit_touches_leading_indent(e, &base_tokens)))
    {
        return None;
    }

    for eo in &ours_edits {
        for et in &theirs_edits {
            if token_edits_conflict(&eo.base_range, &et.base_range) {
                return None;
            }
        }
    }

    let mut all_edits = ours_edits;
    all_edits.extend(theirs_edits);
    all_edits.sort_by_key(|e| (e.base_range.start, e.base_range.end, !e.from_ours));

    let mut merged = String::with_capacity(ours_line.len().max(theirs_line.len()));
    let mut cursor = 0;
    for edit in all_edits {
        if edit.base_range.start < cursor {
            return None;
        }
        for tok in &base_tokens[cursor..edit.base_range.start] {
            merged.push_str(tok);
        }
        for tok in edit.replacement {
            merged.push_str(tok);
        }
        cursor = edit.base_range.end;
    }
    for tok in &base_tokens[cursor..] {
        merged.push_str(tok);
    }

    Some(merged)
}

fn try_same_line_token_merge(
    base_text: &str,
    ours_text: &str,
    theirs_text: &str,
    path: &str,
    eol: &'static str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    let base_lines = content_lines(base_text);
    let ours_lines = content_lines(ours_text);
    let theirs_lines = content_lines(theirs_text);

    if base_lines.is_empty()
        || base_lines.len() != ours_lines.len()
        || base_lines.len() != theirs_lines.len()
    {
        return None;
    }

    let mut any_shared_line_merge = false;
    let indent_sensitive = is_indentation_sensitive(path);
    let mut merged_lines = Vec::with_capacity(base_lines.len());
    for i in 0..base_lines.len() {
        if base_lines[i] != ours_lines[i]
            && base_lines[i] != theirs_lines[i]
            && ours_lines[i] != theirs_lines[i]
        {
            any_shared_line_merge = true;
        }
        merged_lines.push(merge_single_line_tokens(
            base_lines[i],
            ours_lines[i],
            theirs_lines[i],
            indent_sensitive,
        )?);
    }

    if !any_shared_line_merge {
        return None;
    }

    let mut out = String::new();
    for line in merged_lines {
        out.push_str(&line);
        out.push_str(eol);
    }

    Some(AutoResolution {
        replacement: finalize_replacement(out, closing_has_eol),
        reason: AutoResolveReason::SameLineTokenMerge,
        fully_resolved: true,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportLang {
    Rust,
    JsTs,
    Python,
    CCpp,
    Go,
    Java,
}

impl ImportLang {
    fn from_path(path: &str) -> Option<Self> {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)?;
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Some(Self::JsTs),
            "py" | "pyi" => Some(Self::Python),
            "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx" | "m" | "mm" => {
                Some(Self::CCpp)
            }
            "go" => Some(Self::Go),
            "java" => Some(Self::Java),
            _ => None,
        }
    }

    fn is_single_line_import(self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        match self {
            Self::Rust => {
                let rest = if let Some(after) = trimmed.strip_prefix("pub") {
                    let after = after.trim_start();
                    if let Some(paren_rest) = after.strip_prefix('(') {
                        let Some((_, tail)) = paren_rest.split_once(')') else {
                            return false;
                        };
                        tail.trim_start()
                    } else if after.starts_with("use ") {
                        after
                    } else {
                        return false;
                    }
                } else {
                    trimmed
                };
                rest.starts_with("use ") && trimmed.ends_with(';') && !trimmed.contains('\n')
            }
            Self::JsTs => {
                let unclosed_brace = trimmed.contains('{') && !trimmed.contains('}');
                if unclosed_brace {
                    return false;
                }
                if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
                    true
                } else if trimmed.starts_with("export ") && trimmed.contains(" from ") {
                    true
                } else {
                    false
                }
            }
            Self::Python => {
                if trimmed.ends_with('(') || trimmed.ends_with('\\') {
                    return false;
                }
                trimmed.starts_with("import ")
                    || (trimmed.starts_with("from ") && trimmed.contains(" import "))
            }
            Self::CCpp => {
                let Some(after_hash) = trimmed.strip_prefix('#') else {
                    return false;
                };
                let after_hash = after_hash.trim_start();
                let Some(after_inc) = after_hash.strip_prefix("include") else {
                    return false;
                };
                after_inc.starts_with([' ', '\t', '"', '<'])
            }
            Self::Go => {
                let Some(rest) = trimmed.strip_prefix("import ") else {
                    return false;
                };
                let rest = rest.trim_start();
                !rest.starts_with('(') && rest.contains('"')
            }
            Self::Java => {
                (trimmed.starts_with("import ") || trimmed.starts_with("import\t"))
                    && trimmed.ends_with(';')
            }
        }
    }
}

fn all_non_empty_lines_are_imports(lines: &[&str], lang: ImportLang) -> bool {
    lines
        .iter()
        .all(|l| l.trim().is_empty() || lang.is_single_line_import(l))
}

fn try_import_block_merge(
    base_text: &str,
    ours_text: &str,
    theirs_text: &str,
    path: &str,
    eol: &'static str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    let lang = ImportLang::from_path(path)?;
    let base_lines = content_lines(base_text);
    let ours_lines = content_lines(ours_text);
    let theirs_lines = content_lines(theirs_text);

    let has_any_import = ours_lines
        .iter()
        .chain(theirs_lines.iter())
        .any(|l| !l.trim().is_empty());
    if !has_any_import {
        return None;
    }

    if !all_non_empty_lines_are_imports(&base_lines, lang)
        || !all_non_empty_lines_are_imports(&ours_lines, lang)
        || !all_non_empty_lines_are_imports(&theirs_lines, lang)
    {
        return None;
    }

    let base_set: HashSet<&str> = base_lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let theirs_set: HashSet<&str> = theirs_lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();

    let mut merged: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    for &line in &ours_lines {
        let key = line.trim();
        if key.is_empty() {
            continue;
        }
        // Keep unless present in Base and explicitly removed by Theirs.
        if base_set.contains(key) && !theirs_set.contains(key) {
            continue;
        }
        if seen.insert(key) {
            merged.push(line);
        }
    }

    // Insert lines added by Theirs relative to their following anchor in `merged`.
    let mut anchor_idx = merged.len();
    for &line in theirs_lines.iter().rev() {
        let key = line.trim();
        if key.is_empty() {
            continue;
        }
        if let Some(pos) = merged.iter().position(|existing| existing.trim() == key) {
            anchor_idx = pos;
        } else if !base_set.contains(key) && seen.insert(key) {
            merged.insert(anchor_idx, line);
        }
    }

    let out = join_lines(&merged, eol);
    Some(AutoResolution {
        replacement: finalize_replacement(out, closing_has_eol),
        reason: AutoResolveReason::ImportBlockMerge,
        fully_resolved: true,
    })
}

fn tree_sitter_language_for_path(path: &str) -> Option<(&'static str, tree_sitter::Language)> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    let lang_name = match ext.as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" | "pyi" => "python",
        "c" => "c",
        "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx" => "cpp",
        "css" => "css",
        "html" | "htm" => "html",
        "bash" | "sh" => "bash",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" => "markdown",
        _ => return None,
    };
    let config = LanguageRegistry::singleton().language(lang_name)?;
    let language = config.language?;
    Some((lang_name, language))
}

fn node_has_missing_or_error(node: Node<'_>) -> bool {
    if node.has_error() || node.is_missing() || node.is_error() {
        return true;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if node_has_missing_or_error(child) {
            return true;
        }
    }
    false
}

fn node_text<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    node.utf8_text(source.as_bytes()).ok()
}

fn extract_c_declarator_name(node: Node<'_>, source: &str) -> Option<String> {
    match node.kind() {
        "identifier" | "field_identifier" | "type_identifier" | "qualified_identifier" => {
            node_text(node, source).map(str::to_owned)
        }
        _ => {
            if let Some(decl) = node.child_by_field_name("declarator") {
                return extract_c_declarator_name(decl, source);
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(found) = extract_c_declarator_name(child, source) {
                    return Some(found);
                }
            }
            None
        }
    }
}

fn collect_rust_symbols(node: Node<'_>, source: &str, out: &mut HashSet<String>) {
    match node.kind() {
        "function_item"
        | "function_signature_item"
        | "struct_item"
        | "enum_item"
        | "trait_item"
        | "type_item"
        | "const_item"
        | "static_item"
        | "mod_item"
        | "macro_definition" => {
            if let Some(name) = node
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source))
            {
                out.insert(name.to_owned());
            }
        }
        "impl_item" => {
            let ty = node
                .child_by_field_name("type")
                .and_then(|n| node_text(n, source))
                .unwrap_or("");
            let tr = node
                .child_by_field_name("trait")
                .and_then(|n| node_text(n, source));
            let prefix = match tr {
                Some(tr) => format!("{tr} for {ty}"),
                None => ty.to_owned(),
            };
            let mut found_member = false;
            if let Some(body) = node.child_by_field_name("body") {
                let mut cursor = body.walk();
                for child in body.named_children(&mut cursor) {
                    if let Some(name) = child
                        .child_by_field_name("name")
                        .and_then(|n| node_text(n, source))
                    {
                        found_member = true;
                        out.insert(format!("{prefix}::{name}"));
                    }
                }
            }
            if !found_member && !prefix.is_empty() {
                out.insert(format!("impl {prefix}"));
            }
        }
        "attribute_item" | "line_comment" | "block_comment" => {}
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() != "declaration_list" {
                    collect_rust_symbols(child, source, out);
                }
            }
        }
    }
}

fn collect_js_ts_symbols(node: Node<'_>, source: &str, out: &mut HashSet<String>) {
    match node.kind() {
        "export_statement" => {
            if let Some(decl) = node.child_by_field_name("declaration") {
                collect_js_ts_symbols(decl, source, out);
            } else {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    collect_js_ts_symbols(child, source, out);
                }
            }
        }
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "interface_declaration"
        | "type_alias_declaration"
        | "enum_declaration"
        | "internal_module"
        | "module"
        | "method_definition"
        | "public_field_definition" => {
            if let Some(name) = node
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source))
            {
                out.insert(name.to_owned());
            }
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "variable_declarator"
                    && let Some(name) = child
                        .child_by_field_name("name")
                        .and_then(|n| node_text(n, source))
                {
                    out.insert(name.to_owned());
                }
            }
        }
        _ => {}
    }
}

fn collect_python_symbols(node: Node<'_>, source: &str, out: &mut HashSet<String>) {
    match node.kind() {
        "decorated_definition" => {
            if let Some(def) = node.child_by_field_name("definition") {
                collect_python_symbols(def, source, out);
            }
        }
        "function_definition" | "class_definition" => {
            if let Some(name) = node
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source))
            {
                out.insert(name.to_owned());
            }
        }
        "expression_statement" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "assignment"
                    && let Some(left) = child.child_by_field_name("left")
                    && left.kind() == "identifier"
                    && let Some(name) = node_text(left, source)
                {
                    out.insert(name.to_owned());
                }
            }
        }
        _ => {}
    }
}

fn collect_c_cpp_symbols(node: Node<'_>, source: &str, out: &mut HashSet<String>) {
    match node.kind() {
        "function_definition" | "declaration" | "type_definition" => {
            if let Some(decl) = node.child_by_field_name("declarator")
                && let Some(name) = extract_c_declarator_name(decl, source)
            {
                out.insert(name);
            }
        }
        "struct_specifier"
        | "enum_specifier"
        | "union_specifier"
        | "class_specifier"
        | "namespace_definition" => {
            if let Some(name) = node
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source))
            {
                out.insert(name.to_owned());
            }
        }
        _ => {}
    }
}

fn collect_toml_yaml_symbols(node: Node<'_>, source: &str, out: &mut HashSet<String>) {
    match node.kind() {
        "table" | "table_array_element" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if matches!(child.kind(), "bare_key" | "quoted_key" | "dotted_key")
                    && let Some(name) = node_text(child, source)
                {
                    out.insert(format!("[{name}]"));
                    break;
                }
            }
        }
        "pair" | "block_mapping_pair" => {
            if let Some(key) = node
                .child_by_field_name("key")
                .or_else(|| node.named_child(0))
                && let Some(name) = node_text(key, source)
            {
                out.insert(name.to_owned());
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_toml_yaml_symbols(child, source, out);
            }
        }
    }
}

fn collect_tree_sitter_symbols(lang_name: &str, root: Node<'_>, source: &str) -> HashSet<String> {
    let mut symbols = HashSet::new();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        match lang_name {
            "rust" => collect_rust_symbols(child, source, &mut symbols),
            "typescript" | "tsx" | "javascript" => {
                collect_js_ts_symbols(child, source, &mut symbols)
            }
            "python" => collect_python_symbols(child, source, &mut symbols),
            "c" | "cpp" => collect_c_cpp_symbols(child, source, &mut symbols),
            "toml" | "yaml" => collect_toml_yaml_symbols(child, source, &mut symbols),
            _ => {
                if let Some(name) = child
                    .child_by_field_name("name")
                    .and_then(|n| node_text(n, source))
                {
                    symbols.insert(name.to_owned());
                }
            }
        }
    }
    symbols
}

fn delimiters_balanced(text: &str) -> bool {
    let mut stack = Vec::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;

    for ch in text.chars() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '(' | '[' | '{' => stack.push(ch),
            ')' => {
                if stack.pop() != Some('(') {
                    return false;
                }
            }
            ']' => {
                if stack.pop() != Some('[') {
                    return false;
                }
            }
            '}' => {
                if stack.pop() != Some('{') {
                    return false;
                }
            }
            _ => {}
        }
    }
    in_quote.is_none() && stack.is_empty()
}

fn collect_structural_declaration_symbols(text: &str) -> HashSet<String> {
    let mut symbols = HashSet::new();
    const KEYWORDS: &[&str] = &[
        "fn",
        "func",
        "fun",
        "function",
        "def",
        "class",
        "struct",
        "enum",
        "interface",
        "trait",
        "type",
        "const",
        "let",
        "var",
        "val",
        "mod",
        "module",
    ];
    for line in content_lines(text) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|t| !t.is_empty())
            .collect();
        for pair in tokens.windows(2) {
            if KEYWORDS.contains(&pair[0]) {
                symbols.insert(pair[1].to_owned());
                break;
            }
        }
    }
    symbols
}

fn combined_addition_text(ours_text: &str, theirs_text: &str, eol: &'static str) -> String {
    let needs_blank_sep = (ours_text.lines().count() > 1 || theirs_text.lines().count() > 1)
        && !ours_text.ends_with(&format!("{eol}{eol}"))
        && !theirs_text.starts_with(eol);
    let mut out = normalize_eol(ours_text, eol);
    if !out.ends_with(eol) {
        out.push_str(eol);
    }
    if needs_blank_sep {
        out.push_str(eol);
    }
    out.push_str(&normalize_eol(theirs_text, eol));
    out
}

fn try_independent_additions(
    ours_text: &str,
    theirs_text: &str,
    path: &str,
    eol: &'static str,
    closing_has_eol: bool,
) -> Option<AutoResolution> {
    if ours_text.trim().is_empty() || theirs_text.trim().is_empty() {
        return None;
    }

    if let Some((lang_name, language)) = tree_sitter_language_for_path(path) {
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;

        let ours_tree = parser.parse(ours_text, None)?;
        let theirs_tree = parser.parse(theirs_text, None)?;
        if node_has_missing_or_error(ours_tree.root_node())
            || node_has_missing_or_error(theirs_tree.root_node())
        {
            return None;
        }

        let ours_symbols = collect_tree_sitter_symbols(lang_name, ours_tree.root_node(), ours_text);
        let theirs_symbols =
            collect_tree_sitter_symbols(lang_name, theirs_tree.root_node(), theirs_text);

        if ours_symbols.is_empty() || theirs_symbols.is_empty() {
            return None;
        }
        if ours_symbols.intersection(&theirs_symbols).next().is_some() {
            return None;
        }

        let combined = combined_addition_text(ours_text, theirs_text, eol);
        let combined_tree = parser.parse(&combined, None)?;
        if node_has_missing_or_error(combined_tree.root_node()) {
            return None;
        }

        return Some(AutoResolution {
            replacement: finalize_replacement(combined, closing_has_eol),
            reason: AutoResolveReason::IndependentAdditions,
            fully_resolved: true,
        });
    }

    // Fallback structural block analysis when no tree-sitter grammar is registered.
    if !delimiters_balanced(ours_text) || !delimiters_balanced(theirs_text) {
        return None;
    }
    let ours_symbols = collect_structural_declaration_symbols(ours_text);
    let theirs_symbols = collect_structural_declaration_symbols(theirs_text);
    if ours_symbols.is_empty()
        || theirs_symbols.is_empty()
        || ours_symbols.intersection(&theirs_symbols).next().is_some()
    {
        return None;
    }

    let combined = combined_addition_text(ours_text, theirs_text, eol);
    Some(AutoResolution {
        replacement: finalize_replacement(combined, closing_has_eol),
        reason: AutoResolveReason::IndependentAdditions,
        fully_resolved: true,
    })
}

/// Builds a single byte-range edit `(conflict.byte_range, replacement)` for the given `choice`.
///
/// Returns `None` when `choice` is [`ConflictChoice::Auto`] and no auto-resolution is available.
pub fn resolve_conflict_edit(
    text: &str,
    conflict: &ParsedConflict,
    analysis: Option<&ConflictAnalysisEntry>,
    choice: ConflictChoice,
) -> Option<(Range<usize>, String)> {
    let closing_has_eol = text[conflict.byte_range.clone()].ends_with('\n');
    let replacement = match choice {
        ConflictChoice::Ours => finalize_replacement(
            text[conflict.ours_byte_range.clone()].to_owned(),
            closing_has_eol,
        ),
        ConflictChoice::Theirs => finalize_replacement(
            text[conflict.theirs_byte_range.clone()].to_owned(),
            closing_has_eol,
        ),
        ConflictChoice::BothOursFirst => {
            let ours = &text[conflict.ours_byte_range.clone()];
            let theirs = &text[conflict.theirs_byte_range.clone()];
            finalize_replacement(format!("{ours}{theirs}"), closing_has_eol)
        }
        ConflictChoice::BothTheirsFirst => {
            let ours = &text[conflict.ours_byte_range.clone()];
            let theirs = &text[conflict.theirs_byte_range.clone()];
            finalize_replacement(format!("{theirs}{ours}"), closing_has_eol)
        }
        ConflictChoice::Auto => {
            let auto = analysis?.auto_resolve.as_ref()?;
            finalize_replacement(auto.replacement.clone(), closing_has_eol)
        }
    };

    Some((conflict.byte_range.clone(), replacement))
}

/// Builds non-overlapping byte-range edits sorted by start offset for all conflicts, along with
/// an [`AutoResolveSummary`]. Suitable for applying atomically as a single undoable edit step.
pub fn resolve_all_conflicts_edits(
    text: &str,
    conflicts: &[ParsedConflict],
    analyses: &[ConflictAnalysisEntry],
    choice: ConflictChoice,
) -> (Vec<(Range<usize>, String)>, AutoResolveSummary) {
    let analysis_by_index: HashMap<usize, &ConflictAnalysisEntry> = analyses
        .iter()
        .map(|entry| (entry.conflict_index, entry))
        .collect();

    let mut edits = Vec::new();
    let mut summary = AutoResolveSummary::default();

    for conflict in conflicts {
        let analysis = analysis_by_index.get(&conflict.index).copied();
        match choice {
            ConflictChoice::Auto => {
                if let Some(auto) = analysis.and_then(|a| a.auto_resolve.as_ref()) {
                    if let Some(edit) = resolve_conflict_edit(text, conflict, analysis, choice) {
                        edits.push(edit);
                    }
                    if auto.fully_resolved {
                        summary.resolved_count += 1;
                    } else {
                        summary.narrowed_count += 1;
                        summary.remaining_count += 1;
                    }
                    summary.reasons.push(auto.reason);
                } else {
                    summary.remaining_count += 1;
                }
            }
            _ => {
                if let Some(edit) = resolve_conflict_edit(text, conflict, analysis, choice) {
                    edits.push(edit);
                    summary.resolved_count += 1;
                }
            }
        }
    }

    edits.sort_by_key(|(range, _)| range.start);
    (edits, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_edits(text: &str, edits: &[(Range<usize>, String)]) -> String {
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (range, replacement) in edits {
            assert!(
                range.start >= cursor,
                "edits must be sorted and non-overlapping"
            );
            out.push_str(&text[cursor..range.start]);
            out.push_str(replacement);
            cursor = range.end;
        }
        out.push_str(&text[cursor..]);
        out
    }

    #[test]
    fn parses_two_way_and_diff3_conflicts_with_exact_ranges() {
        let text = "\
before
<<<<<<< HEAD
ours 1
ours 2
=======
theirs 1
>>>>>>> feature
middle
<<<<<<< ours
o
||||||| base
b
=======
t
>>>>>>> theirs
after
";
        let parsed = parse_conflicts_in_text(text);
        assert!(parsed.malformed_marker_lines.is_empty());
        assert_eq!(parsed.conflicts.len(), 2);

        let c0 = &parsed.conflicts[0];
        assert_eq!(c0.index, 0);
        assert_eq!(c0.opening_line, 1);
        assert_eq!(c0.base_marker_line, None);
        assert_eq!(c0.separator_line, 4);
        assert_eq!(c0.closing_line, 6);
        assert_eq!(c0.ours_lines, 2..4);
        assert_eq!(c0.base_lines, None);
        assert_eq!(c0.theirs_lines, 5..6);
        assert_eq!(c0.ours_label, "HEAD");
        assert_eq!(c0.base_label, None);
        assert_eq!(c0.theirs_label, "feature");
        assert_eq!(&text[c0.ours_byte_range.clone()], "ours 1\nours 2\n");
        assert_eq!(&text[c0.theirs_byte_range.clone()], "theirs 1\n");
        assert_eq!(c0.line_ending, "\n");

        let c1 = &parsed.conflicts[1];
        assert_eq!(c1.index, 1);
        assert_eq!(c1.base_marker_line, Some(10));
        assert_eq!(c1.base_lines, Some(11..12));
        assert_eq!(c1.base_label.as_deref(), Some("base"));
        assert_eq!(&text[c1.base_byte_range.clone().unwrap()], "b\n");
    }

    #[test]
    fn markdown_setext_heading_is_not_a_conflict_marker() {
        let md = "\
Project Title
=============

Some paragraph.

Section
=======
More text.
";
        let parsed = parse_conflicts_in_text(md);
        assert!(parsed.conflicts.is_empty());
        assert!(parsed.malformed_marker_lines.is_empty());
        assert!(!has_any_conflict_markers(md));
    }

    #[test]
    fn detects_unclosed_nested_and_stray_malformed_markers() {
        let unclosed = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n";
        let res = parse_conflicts_in_text(unclosed);
        assert!(res.conflicts.is_empty());
        assert_eq!(res.malformed_marker_lines, vec![1]);
        assert!(has_any_conflict_markers(unclosed));

        let nested = "\
<<<<<<< outer
<<<<<<< inner
a
=======
b
>>>>>>> inner
=======
c
>>>>>>> outer
";
        let res = parse_conflicts_in_text(nested);
        assert!(res.conflicts.is_empty());
        assert!(!res.malformed_marker_lines.is_empty());
        assert!(has_any_conflict_markers(nested));

        let stray_end = "hello\n>>>>>>> stray\nworld\n";
        let res = parse_conflicts_in_text(stray_end);
        assert!(res.conflicts.is_empty());
        assert_eq!(res.malformed_marker_lines, vec![1]);
        assert!(has_any_conflict_markers(stray_end));
    }

    #[test]
    fn preserves_crlf_and_trailing_newline_and_eof_without_newline() {
        let crlf =
            "top\r\n<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> branch\r\nbottom\r\n";
        let parsed = parse_conflicts_in_text(crlf);
        assert_eq!(parsed.conflicts.len(), 1);
        assert_eq!(parsed.conflicts[0].line_ending, "\r\n");
        let edit =
            resolve_conflict_edit(crlf, &parsed.conflicts[0], None, ConflictChoice::Ours).unwrap();
        assert_eq!(apply_edits(crlf, &[edit]), "top\r\nours\r\nbottom\r\n");

        // Empty ours section should remove the conflict block cleanly without leaving blank lines.
        let empty_ours = "top\n<<<<<<< HEAD\n=======\ntheirs\n>>>>>>> branch\nbottom\n";
        let parsed_empty = parse_conflicts_in_text(empty_ours);
        let edit_empty = resolve_conflict_edit(
            empty_ours,
            &parsed_empty.conflicts[0],
            None,
            ConflictChoice::Ours,
        )
        .unwrap();
        assert_eq!(apply_edits(empty_ours, &[edit_empty]), "top\nbottom\n");

        // Conflict at EOF without trailing newline should not invent a trailing newline.
        let no_eof_nl = "top\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch";
        let parsed_no_nl = parse_conflicts_in_text(no_eof_nl);
        let edit_no_nl = resolve_conflict_edit(
            no_eof_nl,
            &parsed_no_nl.conflicts[0],
            None,
            ConflictChoice::Ours,
        )
        .unwrap();
        assert_eq!(apply_edits(no_eof_nl, &[edit_no_nl]), "top\nours");
    }

    #[test]
    fn resolves_identical_sides_even_across_crlf_vs_lf() {
        let disk = "<<<<<<< HEAD\r\nlet x = 1;\r\n=======\nlet x = 1;\n>>>>>>> branch\r\n";
        let parsed = parse_conflicts_in_text(disk);
        let analyses = analyze_conflicts(disk, None, None, None, "src/lib.rs");
        let auto = analyses[0].auto_resolve.as_ref().unwrap();
        assert_eq!(auto.reason, AutoResolveReason::IdenticalSides);
        assert!(auto.fully_resolved);
        let (edits, summary) =
            resolve_all_conflicts_edits(disk, &parsed.conflicts, &analyses, ConflictChoice::Auto);
        assert_eq!(summary.resolved_count, 1);
        assert_eq!(apply_edits(disk, &edits), "let x = 1;\r\n");
    }

    #[test]
    fn non_conflicting_sub_hunks_fully_resolves_and_partially_narrows() {
        // Case 1: Adjacent changes merged by Git into one coarse 2-way conflict -> fully resolved.
        let base = "header\nline_a\nline_b\nfooter\n";
        let ours = "header\nline_a_ours\nline_b\nfooter\n";
        let theirs = "header\nline_a\nline_b_theirs\nfooter\n";
        let disk = "\
header
<<<<<<< HEAD
line_a_ours
line_b
=======
line_a
line_b_theirs
>>>>>>> branch
footer
";
        let parsed = parse_conflicts_in_text(disk);
        let analyses = analyze_conflicts(disk, Some(base), Some(ours), Some(theirs), "notes.txt");
        assert_eq!(
            analyses[0].resolved_base_text.as_deref(),
            Some("line_a\nline_b\n")
        );
        let auto = analyses[0].auto_resolve.as_ref().unwrap();
        assert_eq!(auto.reason, AutoResolveReason::NonConflictingSubHunks);
        assert!(auto.fully_resolved);
        let (edits, summary) =
            resolve_all_conflicts_edits(disk, &parsed.conflicts, &analyses, ConflictChoice::Auto);
        assert_eq!(summary.resolved_count, 1);
        assert_eq!(
            apply_edits(disk, &edits),
            "header\nline_a_ours\nline_b_theirs\nfooter\n"
        );

        // Case 2: Non-conflicting prefix + true conflict middle -> cleanly narrowed block.
        let base2 = "start\nprefix\nmid\nsuffix\nend\n";
        let ours2 = "start\nprefix_ours\nmid_ours\nsuffix\nend\n";
        let theirs2 = "start\nprefix\nmid_theirs\nsuffix_theirs\nend\n";
        let disk2 = "\
start
<<<<<<< ours_lbl
prefix_ours
mid_ours
suffix
=======
prefix
mid_theirs
suffix_theirs
>>>>>>> theirs_lbl
end
";
        let parsed2 = parse_conflicts_in_text(disk2);
        let analyses2 =
            analyze_conflicts(disk2, Some(base2), Some(ours2), Some(theirs2), "notes.txt");
        let auto2 = analyses2[0].auto_resolve.as_ref().unwrap();
        assert_eq!(auto2.reason, AutoResolveReason::NonConflictingSubHunks);
        assert!(!auto2.fully_resolved);
        let (edits2, summary2) = resolve_all_conflicts_edits(
            disk2,
            &parsed2.conflicts,
            &analyses2,
            ConflictChoice::Auto,
        );
        assert_eq!(summary2.narrowed_count, 1);
        assert_eq!(summary2.remaining_count, 1);
        assert_eq!(
            apply_edits(disk2, &edits2),
            "\
start
prefix_ours
<<<<<<< ours_lbl
mid_ours
=======
mid_theirs
>>>>>>> theirs_lbl
suffix_theirs
end
"
        );
    }

    #[test]
    fn whitespace_only_adopts_substantive_side_and_guards_python_indent() {
        let base = "fn demo() {\n    let a = foo(1, 2);\n}\n";
        let ours = "fn demo() {\n  let a = foo( 1 ,  2 );\n\n}\n";
        let theirs = "fn demo() {\n    let a = foo(1, 99);\n}\n";
        let disk = "\
fn demo() {
<<<<<<< HEAD
  let a = foo( 1 ,  2 );

=======
    let a = foo(1, 99);
>>>>>>> feat
}
";
        let parsed = parse_conflicts_in_text(disk);
        let analyses = analyze_conflicts(disk, Some(base), Some(ours), Some(theirs), "src/main.rs");
        let auto = analyses[0].auto_resolve.as_ref().unwrap();
        assert_eq!(auto.reason, AutoResolveReason::WhitespaceOnly);
        assert!(auto.fully_resolved);
        let (edits, _) =
            resolve_all_conflicts_edits(disk, &parsed.conflicts, &analyses, ConflictChoice::Auto);
        assert_eq!(apply_edits(disk, &edits), theirs);

        // In Python, indentation change is semantic and must NOT be treated as whitespace-only.
        let py_disk = "\
<<<<<<< HEAD
return 1
||||||| base
    return 1
=======
    return 2
>>>>>>> feat
";
        let py_analyses = analyze_conflicts(py_disk, None, None, None, "app.py");
        assert!(py_analyses[0].auto_resolve.is_none());

        // Even with a shared `def f():` header, the indentation conflict itself is never
        // auto-resolved (at most narrowed down to the differing body line).
        let py_multi = "\
<<<<<<< HEAD
def f():
return 1
||||||| base
def f():
    return 1
=======
def f():
    return 2
>>>>>>> feat
";
        let py_multi_analyses = analyze_conflicts(py_multi, None, None, None, "app.py");
        assert!(
            !py_multi_analyses[0]
                .auto_resolve
                .as_ref()
                .is_some_and(|a| a.fully_resolved)
        );
    }

    #[test]
    fn same_line_token_merge_handles_disjoint_and_rejects_overlapping() {
        let disk = "\
<<<<<<< HEAD
let v = compute(alpha_v2, beta);
||||||| base
let v = compute(alpha, beta);
=======
let v = compute(alpha, beta_v2);
>>>>>>> feat
";
        let parsed = parse_conflicts_in_text(disk);
        let analyses = analyze_conflicts(disk, None, None, None, "src/lib.rs");
        let auto = analyses[0].auto_resolve.as_ref().unwrap();
        assert_eq!(auto.reason, AutoResolveReason::SameLineTokenMerge);
        assert!(auto.fully_resolved);
        let (edits, _) =
            resolve_all_conflicts_edits(disk, &parsed.conflicts, &analyses, ConflictChoice::Auto);
        assert_eq!(
            apply_edits(disk, &edits),
            "let v = compute(alpha_v2, beta_v2);\n"
        );

        // Overlapping edits on the same token must NOT auto-resolve.
        let overlapping = "\
<<<<<<< HEAD
let v = compute(alpha_a, beta);
||||||| base
let v = compute(alpha, beta);
=======
let v = compute(alpha_b, beta);
>>>>>>> feat
";
        let analyses_overlap = analyze_conflicts(overlapping, None, None, None, "src/lib.rs");
        assert!(analyses_overlap[0].auto_resolve.is_none());

        // Touching token edits without an unchanged token separator must NOT auto-resolve.
        let touching = "\
<<<<<<< HEAD
let x = a_new + b;
||||||| base
let x = a + b;
=======
let x = a - b;
>>>>>>> feat
";
        let touching_diff = "\
<<<<<<< HEAD
let x = a_new+b;
||||||| base
let x = a+b;
=======
let x = a-b;
>>>>>>> feat
";
        assert!(
            analyze_conflicts(touching, None, None, None, "src/lib.rs")[0]
                .auto_resolve
                .is_some()
        );
        assert!(
            analyze_conflicts(touching_diff, None, None, None, "src/lib.rs")[0]
                .auto_resolve
                .is_none()
        );
    }

    #[test]
    fn import_block_merge_handles_additions_deletions_and_dedup() {
        let disk = "\
<<<<<<< HEAD
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
||||||| base
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
=======
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
>>>>>>> feat
";
        let parsed = parse_conflicts_in_text(disk);
        let analyses = analyze_conflicts(disk, None, None, None, "src/main.rs");
        let auto = analyses[0].auto_resolve.as_ref().unwrap();
        assert_eq!(auto.reason, AutoResolveReason::ImportBlockMerge);
        assert!(auto.fully_resolved);
        let (edits, _) =
            resolve_all_conflicts_edits(disk, &parsed.conflicts, &analyses, ConflictChoice::Auto);
        // `std::fs` was deleted in both (`ours` and `theirs`); `std::io` added by ours;
        // `std::path::Path` and `std::sync::Arc` added by theirs in relative order.
        assert_eq!(
            apply_edits(disk, &edits),
            "\
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
"
        );
    }

    #[test]
    fn independent_additions_rust_and_ts_disjoint_vs_same_symbol_collision() {
        // Add/Add (`AA`) conflict where base_blob is None and both sides add disjoint Rust functions.
        let ours_blob = "pub fn alpha() -> i32 {\n    1\n}\n";
        let theirs_blob = "pub fn beta() -> i32 {\n    2\n}\n";
        let disk = format!("<<<<<<< HEAD\n{ours_blob}=======\n{theirs_blob}>>>>>>> feat\n");
        let parsed = parse_conflicts_in_text(&disk);
        let analyses = analyze_conflicts(
            &disk,
            None,
            Some(ours_blob),
            Some(theirs_blob),
            "src/helpers.rs",
        );
        let auto = analyses[0].auto_resolve.as_ref().unwrap();
        assert_eq!(auto.reason, AutoResolveReason::IndependentAdditions);
        assert!(auto.fully_resolved);
        let (edits, _) =
            resolve_all_conflicts_edits(&disk, &parsed.conflicts, &analyses, ConflictChoice::Auto);
        assert_eq!(
            apply_edits(&disk, &edits),
            "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n"
        );

        // Same symbol name `fn foo()` on both sides must NOT auto-resolve!
        let ours_dup = "pub fn foo() -> i32 {\n    1\n}\n";
        let theirs_dup = "pub fn foo() -> i32 {\n    2\n}\n";
        let disk_dup = format!("<<<<<<< HEAD\n{ours_dup}=======\n{theirs_dup}>>>>>>> feat\n");
        let dup_analyses = analyze_conflicts(
            &disk_dup,
            None,
            Some(ours_dup),
            Some(theirs_dup),
            "src/helpers.rs",
        );
        assert!(dup_analyses[0].auto_resolve.is_none());

        // TypeScript exported declarations with disjoint names -> auto-resolves.
        let ts_disk = "\
<<<<<<< HEAD
export function greet(name: string): string {
    return name;
}
||||||| base
=======
export interface User {
    id: number;
}
>>>>>>> feat
";
        let ts_analyses = analyze_conflicts(ts_disk, None, None, None, "src/index.ts");
        assert_eq!(
            ts_analyses[0].auto_resolve.as_ref().unwrap().reason,
            AutoResolveReason::IndependentAdditions
        );

        // Incomplete syntax on one side must NOT auto-resolve.
        let broken_rust = "\
<<<<<<< HEAD
pub fn alpha() -> i32 {
||||||| base
=======
pub fn beta() -> i32 {
    2
}
>>>>>>> feat
";
        assert!(
            analyze_conflicts(broken_rust, None, None, None, "src/lib.rs")[0]
                .auto_resolve
                .is_none()
        );
    }

    #[test]
    fn inline_diffs_and_atomic_multi_hunk_edits() {
        let disk = "\
use a;
<<<<<<< HEAD
let x = foo(one, two);
=======
let x = foo(one, TWO);
>>>>>>> feat
mid
<<<<<<< HEAD
fn a() {}
||||||| base
=======
fn b() {}
>>>>>>> feat
";
        let parsed = parse_conflicts_in_text(disk);
        let analyses = analyze_conflicts(disk, None, None, None, "src/lib.rs");
        assert_eq!(parsed.conflicts.len(), 2);

        // Hunk 0 has no base -> inline diffs compare ours vs theirs on line 2 (`two`) and line 4 (`TWO`).
        assert_eq!(analyses[0].ours_inline_diffs, vec![(2, 17..20)]);
        assert_eq!(analyses[0].theirs_inline_diffs, vec![(4, 17..20)]);

        // Hunk 0 cannot auto-resolve (no base for SameLineTokenMerge), Hunk 1 can (IndependentAdditions).
        let (edits, summary) =
            resolve_all_conflicts_edits(disk, &parsed.conflicts, &analyses, ConflictChoice::Auto);
        assert_eq!(summary.resolved_count, 1);
        assert_eq!(summary.remaining_count, 1);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].0, parsed.conflicts[1].byte_range);

        // Choosing BothOursFirst resolves all conflicts atomically in sorted order.
        let (all_edits, all_summary) = resolve_all_conflicts_edits(
            disk,
            &parsed.conflicts,
            &analyses,
            ConflictChoice::BothOursFirst,
        );
        assert_eq!(all_summary.resolved_count, 2);
        assert_eq!(all_summary.remaining_count, 0);
        assert_eq!(all_edits.len(), 2);
        let applied = apply_edits(disk, &all_edits);
        assert!(!has_any_conflict_markers(&applied));
    }

    #[test]
    fn extra_edge_cases_utf8_strings_imports_and_impl_methods() {
        // String literal spacing change must NOT be considered WhitespaceOnly.
        let string_ws = "\
<<<<<<< HEAD
let msg = \"hello  world\";
||||||| base
let msg = \"hello world\";
=======
let msg = \"hello\";
>>>>>>> feat
";
        assert!(
            analyze_conflicts(string_ws, None, None, None, "src/lib.rs")[0]
                .auto_resolve
                .is_none()
        );

        // Multi-byte UTF-8 inline diffs & SameLineTokenMerge.
        let utf8_disk = "\
<<<<<<< HEAD
let msg = greet(\"你好\", \"earth\");
||||||| base
let msg = greet(\"你好\", \"world\");
=======
let msg = greet(\"世界\", \"world\");
>>>>>>> feat
";
        let utf8_parsed = parse_conflicts_in_text(utf8_disk);
        let utf8_analyses = analyze_conflicts(utf8_disk, None, None, None, "src/lib.rs");
        assert_eq!(
            utf8_analyses[0].auto_resolve.as_ref().unwrap().reason,
            AutoResolveReason::SameLineTokenMerge
        );
        let (utf8_edits, _) = resolve_all_conflicts_edits(
            utf8_disk,
            &utf8_parsed.conflicts,
            &utf8_analyses,
            ConflictChoice::Auto,
        );
        assert_eq!(
            apply_edits(utf8_disk, &utf8_edits),
            "let msg = greet(\"世界\", \"earth\");\n"
        );
        // Inline diff byte ranges must land on valid UTF-8 boundaries.
        for &(row, ref range) in &utf8_analyses[0].ours_inline_diffs {
            let line = utf8_disk.lines().nth(row).unwrap();
            assert!(line.is_char_boundary(range.start) && line.is_char_boundary(range.end));
        }

        // JS/TS imports merge, while multi-line imports are refused conservatively.
        let ts_imports = "\
<<<<<<< HEAD
import { a } from './a';
import { b } from './b';
||||||| base
import { a } from './a';
=======
import { a } from './a';
import { c } from './c';
>>>>>>> feat
";
        let ts_parsed = parse_conflicts_in_text(ts_imports);
        let ts_analyses = analyze_conflicts(ts_imports, None, None, None, "src/app.ts");
        assert_eq!(
            ts_analyses[0].auto_resolve.as_ref().unwrap().reason,
            AutoResolveReason::ImportBlockMerge
        );
        let (ts_edits, _) = resolve_all_conflicts_edits(
            ts_imports,
            &ts_parsed.conflicts,
            &ts_analyses,
            ConflictChoice::Auto,
        );
        assert_eq!(
            apply_edits(ts_imports, &ts_edits),
            "import { a } from './a';\nimport { b } from './b';\nimport { c } from './c';\n"
        );

        let multiline_ts_import = "\
<<<<<<< HEAD
import {
    a,
} from './mod';
||||||| base
=======
import {
    b,
} from './mod';
>>>>>>> feat
";
        assert!(
            analyze_conflicts(multiline_ts_import, None, None, None, "src/app.ts")[0]
                .auto_resolve
                .is_none()
        );

        // Rust `impl Foo` with disjoint methods resolves, colliding method name refuses.
        let impl_disjoint = "\
<<<<<<< HEAD
impl Foo {
    fn one(&self) {}
}
||||||| base
=======
impl Foo {
    fn two(&self) {}
}
>>>>>>> feat
";
        assert_eq!(
            analyze_conflicts(impl_disjoint, None, None, None, "src/lib.rs")[0]
                .auto_resolve
                .as_ref()
                .unwrap()
                .reason,
            AutoResolveReason::IndependentAdditions
        );

        let impl_collide = "\
<<<<<<< HEAD
impl Foo {
    fn same(&self) -> i32 { 1 }
}
||||||| base
=======
impl Foo {
    fn same(&self) -> i32 { 2 }
}
>>>>>>> feat
";
        assert!(
            analyze_conflicts(impl_collide, None, None, None, "src/lib.rs")[0]
                .auto_resolve
                .is_none()
        );

        // BothTheirsFirst choice order check.
        let manual = "<<<<<<< A\nx\n=======\ny\n>>>>>>> B\n";
        let manual_parsed = parse_conflicts_in_text(manual);
        let edit = resolve_conflict_edit(
            manual,
            &manual_parsed.conflicts[0],
            None,
            ConflictChoice::BothTheirsFirst,
        )
        .unwrap();
        assert_eq!(apply_edits(manual, &[edit]), "y\nx\n");
    }
}
