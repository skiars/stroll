use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Element, ElementId, Entity, FocusHandle,
    Focusable, GlobalElementId, Hitbox, HitboxBehavior, InteractiveElement as _, IntoElement,
    KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _,
    Pixels, Point, Render, ScrollEvent, ShapedLine, Styled as _, Subscription, Task, TextAlign,
    TextRun, Window, div, fill, point, prelude::*, px, size,
};
use gpui_base::input::HighlightStyleResolver;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use regex::bytes::RegexBuilder;
use rust_i18n::t;

use super::{
    format_binary_size, search_field_background,
    viewport_highlight::{LexicalKind, tokenize_line_slice},
};

pub(crate) const BLOCK_SIZE: usize = 64 * 1024;
pub(crate) const MAX_CACHED_BLOCKS: usize = 256;
pub(crate) const LINE_INDEX_STRIDE: usize = 1024;
const INITIAL_SYNC_INDEX_BYTES: usize = 256 * 1024;
const SCAN_CHUNK_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_COPY_BYTES: usize = 16 * 1024 * 1024;
const MAX_FIND_HITS: usize = 100_000;
const HORIZONTAL_OVERSCAN_BYTES: usize = 128;
const SCROLLBAR_WIDTH: Pixels = px(10.);
const MIN_THUMB_PX: f64 = 24.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LargeFindHit {
    pub(crate) byte_offset: u64,
    pub(crate) byte_len: usize,
    pub(crate) line: u64,
    pub(crate) col_byte: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct LineWindow {
    pub(crate) text: String,
    pub(crate) window_start_byte: usize,
    pub(crate) line_byte_len: u64,
    pub(crate) starts_mid_line: bool,
    pub(crate) truncated_on_disk: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct IndexSnapshot {
    pub(crate) file_size: u64,
    pub(crate) indexed_bytes: u64,
    pub(crate) total_lines: u64,
    pub(crate) max_line_bytes: u64,
    pub(crate) indexing: bool,
}

struct BlockCache {
    blocks: HashMap<u64, Arc<[u8]>>,
    order: VecDeque<u64>,
    capacity: usize,
}

impl BlockCache {
    fn new(capacity: usize) -> Self {
        Self {
            blocks: HashMap::with_capacity(capacity),
            order: VecDeque::with_capacity(capacity),
            capacity: capacity.max(1),
        }
    }

    fn get(&mut self, block_idx: u64) -> Option<Arc<[u8]>> {
        let block = self.blocks.get(&block_idx)?.clone();
        if self.order.back() != Some(&block_idx)
            && let Some(pos) = self.order.iter().position(|&idx| idx == block_idx)
        {
            self.order.remove(pos);
            self.order.push_back(block_idx);
        }
        Some(block)
    }

    fn insert(&mut self, block_idx: u64, data: Arc<[u8]>) {
        if self.blocks.contains_key(&block_idx) {
            self.blocks.insert(block_idx, data);
            if let Some(pos) = self.order.iter().position(|&idx| idx == block_idx) {
                self.order.remove(pos);
            }
            self.order.push_back(block_idx);
            return;
        }
        while self.blocks.len() >= self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.blocks.remove(&evicted);
            } else {
                break;
            }
        }
        self.blocks.insert(block_idx, data);
        self.order.push_back(block_idx);
    }
}

struct LineIndex {
    checkpoints: Vec<u64>,
    file_size: u64,
    indexed_bytes: u64,
    total_lines: u64,
    max_line_bytes: u64,
    indexing: bool,
}

impl LineIndex {
    fn new(file_size: u64) -> Self {
        Self {
            checkpoints: vec![0],
            file_size,
            indexed_bytes: 0,
            total_lines: 1,
            max_line_bytes: 0,
            indexing: true,
        }
    }
}

fn read_at_exact(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut read = 0usize;
    while read < buf.len() {
        #[cfg(unix)]
        let res = {
            use std::os::unix::fs::FileExt as _;
            file.read_at(&mut buf[read..], offset + read as u64)
        };
        #[cfg(windows)]
        let res = {
            use std::os::windows::fs::FileExt as _;
            file.seek_read(&mut buf[read..], offset + read as u64)
        };
        match res {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(read)
}

pub(crate) struct PagedFileEngine {
    path: PathBuf,
    file: File,
    cache: Mutex<BlockCache>,
    index: RwLock<LineIndex>,
}

impl PagedFileEngine {
    pub(crate) fn open(path: &Path) -> io::Result<Arc<Self>> {
        let file = File::open(path)?;
        let file_size = file.metadata()?.len();
        let engine = Arc::new(Self {
            path: path.to_owned(),
            file,
            cache: Mutex::new(BlockCache::new(MAX_CACHED_BLOCKS)),
            index: RwLock::new(LineIndex::new(file_size)),
        });
        engine.index_initial_sync()?;
        Ok(engine)
    }

    fn read_block(&self, block_idx: u64) -> io::Result<Arc<[u8]>> {
        if let Some(hit) = self.cache.lock().unwrap().get(block_idx) {
            return Ok(hit);
        }
        let offset = block_idx * BLOCK_SIZE as u64;
        let mut buf = vec![0u8; BLOCK_SIZE];
        let n = read_at_exact(&self.file, offset, &mut buf)?;
        buf.truncate(n);
        let arc: Arc<[u8]> = buf.into();
        if n > 0 {
            self.cache.lock().unwrap().insert(block_idx, arc.clone());
        }
        Ok(arc)
    }

    fn read_bytes_range(&self, start: u64, len: usize) -> io::Result<(Vec<u8>, bool)> {
        if len == 0 {
            return Ok((Vec::new(), false));
        }
        let mut out = Vec::with_capacity(len);
        let mut cursor = start;
        let mut remaining = len;
        let mut hit_eof = false;
        while remaining > 0 {
            let block_idx = cursor / BLOCK_SIZE as u64;
            let in_block = (cursor % BLOCK_SIZE as u64) as usize;
            let block = self.read_block(block_idx)?;
            if in_block >= block.len() {
                hit_eof = true;
                break;
            }
            let take = (block.len() - in_block).min(remaining);
            out.extend_from_slice(&block[in_block..in_block + take]);
            cursor += take as u64;
            remaining -= take;
            if block.len() < BLOCK_SIZE {
                hit_eof = remaining > 0;
                break;
            }
        }
        Ok((out, hit_eof))
    }

    fn index_initial_sync(&self) -> io::Result<()> {
        let mut buf = vec![0u8; INITIAL_SYNC_INDEX_BYTES];
        let n = read_at_exact(&self.file, 0, &mut buf)?;
        let chunk = &buf[..n];
        let mut idx = self.index.write().unwrap();
        let file_size = idx.file_size;
        let mut line_start = 0u64;
        let mut line_count = 0usize;
        let mut max_line_bytes = 0u64;
        let mut checkpoints = vec![0u64];

        for pos in memchr::memchr_iter(b'\n', chunk) {
            let abs = pos as u64;
            let line_len = abs.saturating_sub(line_start);
            if line_len > max_line_bytes {
                max_line_bytes = line_len;
            }
            line_count += 1;
            let next_start = abs + 1;
            if line_count.is_multiple_of(LINE_INDEX_STRIDE) && next_start < file_size {
                checkpoints.push(next_start);
            }
            line_start = next_start;
        }
        let tail_len = (n as u64).saturating_sub(line_start);
        if tail_len > max_line_bytes {
            max_line_bytes = tail_len;
        }
        idx.checkpoints = checkpoints;
        idx.indexed_bytes = n as u64;
        idx.max_line_bytes = max_line_bytes;
        idx.total_lines = (line_count as u64 + 1).max(1);
        idx.indexing = (n as u64) < file_size;
        Ok(())
    }

    pub(crate) fn scan_remaining_background(
        &self,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(),
    ) {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(_) => return,
        };
        let mut file_size = file.metadata().map_or(0, |m| m.len());
        let mut offset = {
            let mut idx = self.index.write().unwrap();
            idx.file_size = file_size;
            idx.indexed_bytes
        };
        if offset >= file_size {
            let mut idx = self.index.write().unwrap();
            idx.indexing = false;
            on_progress();
            return;
        }

        let mut buf = vec![0u8; SCAN_CHUNK_BYTES];
        let (mut checkpoints, mut line_count, mut max_line_bytes, mut current_line_start) = {
            let idx = self.index.read().unwrap();
            let last_cp_line = (idx.checkpoints.len().saturating_sub(1)) * LINE_INDEX_STRIDE;
            (
                idx.checkpoints.clone(),
                idx.total_lines.saturating_sub(1),
                idx.max_line_bytes,
                if last_cp_line as u64 == idx.total_lines.saturating_sub(1) {
                    *idx.checkpoints.last().unwrap_or(&0)
                } else {
                    0
                },
            )
        };

        // Recompute exact start of the currently open trailing line from the initial slice if needed
        if current_line_start == 0 && offset > 0 {
            let last_cp = *checkpoints.last().unwrap_or(&0);
            if offset > last_cp && offset - last_cp <= INITIAL_SYNC_INDEX_BYTES as u64 {
                let mut tmp = vec![0u8; (offset - last_cp) as usize];
                if let Ok(n) = read_at_exact(&file, last_cp, &mut tmp) {
                    for pos in memchr::memchr_iter(b'\n', &tmp[..n]) {
                        current_line_start = last_cp + pos as u64 + 1;
                    }
                }
            } else {
                current_line_start = offset;
            }
        }

        let mut last_notify = Instant::now();
        while !cancel.load(Ordering::Relaxed) {
            let to_read = ((file_size.saturating_sub(offset)) as usize).min(SCAN_CHUNK_BYTES);
            if to_read == 0 {
                let actual = file.metadata().map_or(file_size, |m| m.len());
                if actual <= offset {
                    file_size = actual.min(offset);
                    break;
                }
                file_size = actual;
                continue;
            }
            let n = match read_at_exact(&file, offset, &mut buf[..to_read]) {
                Ok(n) => n,
                Err(_) => break,
            };
            if n == 0 {
                // Concurrent truncation.
                file_size = offset;
                break;
            }
            let chunk = &buf[..n];
            for pos in memchr::memchr_iter(b'\n', chunk) {
                let abs = offset + pos as u64;
                let line_len = abs.saturating_sub(current_line_start);
                if line_len > max_line_bytes {
                    max_line_bytes = line_len;
                }
                line_count += 1;
                current_line_start = abs + 1;
                if (line_count as usize).is_multiple_of(LINE_INDEX_STRIDE) {
                    checkpoints.push(current_line_start);
                }
            }
            offset += n as u64;
            let tail = offset.saturating_sub(current_line_start);
            if tail > max_line_bytes {
                max_line_bytes = tail;
            }
            if last_notify.elapsed() >= Duration::from_millis(50) {
                if let Ok(mut idx) = self.index.write() {
                    idx.checkpoints = checkpoints.clone();
                    idx.indexed_bytes = offset;
                    idx.total_lines = (line_count + 1).max(1);
                    idx.max_line_bytes = max_line_bytes;
                    idx.file_size = file_size;
                    idx.indexing = offset < file_size;
                }
                on_progress();
                last_notify = Instant::now();
            }
        }

        if !cancel.load(Ordering::Relaxed) {
            if let Ok(mut idx) = self.index.write() {
                idx.checkpoints = checkpoints;
                idx.indexed_bytes = offset;
                idx.file_size = file_size;
                idx.total_lines = (line_count + 1).max(1);
                idx.max_line_bytes = max_line_bytes;
                idx.indexing = false;
            }
            on_progress();
        }
    }

    pub(crate) fn snapshot(&self) -> IndexSnapshot {
        let idx = self.index.read().unwrap();
        IndexSnapshot {
            file_size: idx.file_size,
            indexed_bytes: idx.indexed_bytes,
            total_lines: idx.total_lines,
            max_line_bytes: idx.max_line_bytes,
            indexing: idx.indexing,
        }
    }

    pub(crate) fn line_start_offset(&self, line_idx: u64) -> io::Result<Option<u64>> {
        let (cp_offset, rem_lines, file_size) = {
            let idx = self.index.read().unwrap();
            if line_idx >= idx.total_lines && !idx.indexing {
                return Ok(None);
            }
            let cp_i = ((line_idx as usize) / LINE_INDEX_STRIDE).min(idx.checkpoints.len() - 1);
            let cp_line = (cp_i * LINE_INDEX_STRIDE) as u64;
            (
                idx.checkpoints[cp_i],
                line_idx.saturating_sub(cp_line),
                idx.file_size,
            )
        };
        if rem_lines == 0 {
            return Ok(Some(cp_offset));
        }
        let mut cursor = cp_offset;
        let mut needed = rem_lines;
        while needed > 0 && cursor < file_size {
            let block_idx = cursor / BLOCK_SIZE as u64;
            let in_block = (cursor % BLOCK_SIZE as u64) as usize;
            let block = self.read_block(block_idx)?;
            if in_block >= block.len() {
                return Ok(None);
            }
            let slice = &block[in_block..];
            for pos in memchr::memchr_iter(b'\n', slice) {
                needed -= 1;
                if needed == 0 {
                    return Ok(Some(cursor + pos as u64 + 1));
                }
            }
            cursor += slice.len() as u64;
            if block.len() < BLOCK_SIZE {
                break;
            }
        }
        Ok((needed == 0).then_some(cursor))
    }

    fn probe_line_end_bounded(
        &self,
        line_start: u64,
        limit: u64,
        file_size: u64,
    ) -> io::Result<(u64, bool)> {
        let max_end = file_size.min(line_start.saturating_add(limit));
        let mut cursor = line_start;
        while cursor < max_end {
            let block_idx = cursor / BLOCK_SIZE as u64;
            let in_block = (cursor % BLOCK_SIZE as u64) as usize;
            let block = self.read_block(block_idx)?;
            if in_block >= block.len() {
                return Ok((cursor, true));
            }
            let take = (block.len() - in_block).min((max_end - cursor) as usize);
            let slice = &block[in_block..in_block + take];
            if let Some(pos) = memchr::memchr(b'\n', slice) {
                let mut end = cursor + pos as u64;
                if end > line_start && self.byte_at(end - 1)? == Some(b'\r') {
                    end -= 1;
                }
                return Ok((end, true));
            }
            cursor += take as u64;
            if block.len() < BLOCK_SIZE {
                return Ok((cursor, true));
            }
        }
        Ok((cursor, cursor >= file_size))
    }

    fn byte_at(&self, offset: u64) -> io::Result<Option<u8>> {
        let block_idx = offset / BLOCK_SIZE as u64;
        let in_block = (offset % BLOCK_SIZE as u64) as usize;
        let block = self.read_block(block_idx)?;
        Ok(block.get(in_block).copied())
    }

    pub(crate) fn read_line_window(
        &self,
        line_idx: u64,
        win_start_col_bytes: usize,
        max_bytes: usize,
    ) -> io::Result<Option<LineWindow>> {
        let Some(line_start) = self.line_start_offset(line_idx)? else {
            return Ok(None);
        };
        let snap = self.snapshot();
        // Probe up to 16 KiB ahead of the window to find short/medium exact line lengths;
        // for ultra-long single lines, fall back to bounded/file estimate so rendering stays O(window).
        let probe_limit = (win_start_col_bytes as u64)
            .saturating_add(max_bytes as u64)
            .saturating_add(16 * 1024);
        let (probed_end, exact) =
            self.probe_line_end_bounded(line_start, probe_limit, snap.file_size)?;
        let line_byte_len = if exact {
            probed_end.saturating_sub(line_start)
        } else {
            snap.file_size
                .saturating_sub(line_start)
                .min(snap.max_line_bytes.max(probe_limit))
        };

        let raw_start = win_start_col_bytes.min(line_byte_len as usize);
        let start_abs = line_start + raw_start as u64;
        let mut aligned_start = raw_start;
        // Align forward up to 3 bytes to a UTF-8 starter if starting mid-codepoint.
        if aligned_start > 0 {
            let (probe, _) = self.read_bytes_range(start_abs, 4)?;
            let mut skip = 0usize;
            while skip < probe.len() && skip < 3 && (probe[skip] & 0b1100_0000) == 0b1000_0000 {
                skip += 1;
            }
            if aligned_start + skip <= line_byte_len as usize {
                aligned_start += skip;
            }
        }
        let read_abs = line_start + aligned_start as u64;
        let to_read = if exact {
            (probed_end.saturating_sub(read_abs) as usize).min(max_bytes)
        } else {
            max_bytes.min(line_byte_len.saturating_sub(aligned_start as u64) as usize)
        };
        let (mut bytes, hit_eof) = self.read_bytes_range(read_abs, to_read)?;
        if let Some(nl) = memchr::memchr(b'\n', &bytes) {
            bytes.truncate(nl);
        }
        if bytes.ends_with(b"\r") {
            bytes.pop();
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok(Some(LineWindow {
            text,
            window_start_byte: aligned_start,
            line_byte_len,
            starts_mid_line: aligned_start > 0,
            truncated_on_disk: hit_eof && read_abs + (bytes.len() as u64) < snap.file_size,
        }))
    }

    pub(crate) fn read_range_for_copy(
        &self,
        start_line: u64,
        start_col_byte: usize,
        end_line: u64,
        end_col_byte: usize,
    ) -> io::Result<(String, bool)> {
        let ((l1, c1), (l2, c2)) = if (start_line, start_col_byte) <= (end_line, end_col_byte) {
            ((start_line, start_col_byte), (end_line, end_col_byte))
        } else {
            ((end_line, end_col_byte), (start_line, start_col_byte))
        };
        let Some(off1_base) = self.line_start_offset(l1)? else {
            return Ok((String::new(), false));
        };
        let Some(off2_base) = self.line_start_offset(l2)? else {
            return Ok((String::new(), false));
        };
        let snap = self.snapshot();
        let (end1, _) = self.probe_line_end_bounded(off1_base, c1 as u64 + 64, snap.file_size)?;
        let (end2, _) = self.probe_line_end_bounded(off2_base, c2 as u64 + 64, snap.file_size)?;
        let abs_start = (off1_base + c1 as u64).min(end1);
        let abs_end = (off2_base + c2 as u64).min(end2);
        if abs_end <= abs_start {
            return Ok((String::new(), false));
        }
        let requested = abs_end - abs_start;
        let capped = requested > MAX_COPY_BYTES as u64;
        let take = (requested as usize).min(MAX_COPY_BYTES);
        let (bytes, _) = self.read_bytes_range(abs_start, take)?;
        Ok((String::from_utf8_lossy(&bytes).into_owned(), capped))
    }

    pub(crate) fn scan_find_on_disk(
        &self,
        query: &str,
        case_insensitive: bool,
        regex_mode: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<LargeFindHit>, String> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let file = File::open(&self.path).map_err(|e| format!("{e:#}"))?;
        let file_size = file.metadata().map_err(|e| format!("{e:#}"))?.len();

        let literal_finder = (!regex_mode && !case_insensitive)
            .then(|| memchr::memmem::Finder::new(query.as_bytes()));
        let byte_regex = if literal_finder.is_none() {
            let pat = if regex_mode {
                query.to_owned()
            } else {
                regex::escape(query)
            };
            Some(
                RegexBuilder::new(&pat)
                    .case_insensitive(case_insensitive)
                    .unicode(true)
                    .build()
                    .map_err(|e| format!("{e:#}"))?,
            )
        } else {
            None
        };

        let overlap = (query.len() * 4).max(4096);
        let mut hits = Vec::new();
        let mut offset = 0u64;
        let mut line_idx = 0u64;
        let mut line_start_offset = 0u64;
        let mut carry = Vec::<u8>::new();
        let mut chunk_buf = vec![0u8; SCAN_CHUNK_BYTES];
        let mut next_min_abs = 0u64;

        while offset < file_size && !cancel.load(Ordering::Relaxed) {
            let to_read = ((file_size - offset) as usize).min(SCAN_CHUNK_BYTES);
            let n = read_at_exact(&file, offset, &mut chunk_buf[..to_read])
                .map_err(|e| format!("{e:#}"))?;
            if n == 0 {
                break;
            }
            let new_bytes = &chunk_buf[..n];

            // Build line starts in new_bytes so we can resolve line_idx + col_byte for matches quickly.
            let carry_len = carry.len();
            let combined_base = offset - carry_len as u64;
            let mut combined = Vec::with_capacity(carry_len + n);
            combined.extend_from_slice(&carry);
            combined.extend_from_slice(new_bytes);

            let mut local_matches: Vec<(usize, usize)> = Vec::new();
            if let Some(finder) = &literal_finder {
                let mut pos = 0usize;
                while pos < combined.len() {
                    let Some(rel) = finder.find(&combined[pos..]) else {
                        break;
                    };
                    let s = pos + rel;
                    let e = s + query.len();
                    if combined_base + s as u64 >= next_min_abs {
                        local_matches.push((s, e));
                        next_min_abs = combined_base + e as u64;
                    }
                    pos = e.max(pos + 1);
                }
            } else if let Some(re) = &byte_regex {
                for m in re.find_iter(&combined) {
                    if m.is_empty() {
                        continue;
                    }
                    let abs_s = combined_base + m.start() as u64;
                    if abs_s >= next_min_abs {
                        local_matches.push((m.start(), m.end()));
                        next_min_abs = combined_base + m.end() as u64;
                    }
                }
            }

            // Walk newlines in new_bytes synchronized with matches.
            let mut m_idx = 0usize;
            while m_idx < local_matches.len()
                && combined_base + (local_matches[m_idx].0 as u64) < offset
            {
                let (ms, me) = local_matches[m_idx];
                let abs = combined_base + ms as u64;
                hits.push(LargeFindHit {
                    byte_offset: abs,
                    byte_len: me - ms,
                    line: line_idx,
                    col_byte: abs.saturating_sub(line_start_offset) as usize,
                });
                if hits.len() >= MAX_FIND_HITS {
                    return Ok(hits);
                }
                m_idx += 1;
            }

            for nl_pos in memchr::memchr_iter(b'\n', new_bytes) {
                let nl_abs = offset + nl_pos as u64;
                while m_idx < local_matches.len() {
                    let (ms, me) = local_matches[m_idx];
                    let abs = combined_base + ms as u64;
                    if abs > nl_abs {
                        break;
                    }
                    hits.push(LargeFindHit {
                        byte_offset: abs,
                        byte_len: me - ms,
                        line: line_idx,
                        col_byte: abs.saturating_sub(line_start_offset) as usize,
                    });
                    if hits.len() >= MAX_FIND_HITS {
                        return Ok(hits);
                    }
                    m_idx += 1;
                }
                line_idx += 1;
                line_start_offset = nl_abs + 1;
            }

            while m_idx < local_matches.len() {
                let (ms, me) = local_matches[m_idx];
                let abs = combined_base + ms as u64;
                hits.push(LargeFindHit {
                    byte_offset: abs,
                    byte_len: me - ms,
                    line: line_idx,
                    col_byte: abs.saturating_sub(line_start_offset) as usize,
                });
                if hits.len() >= MAX_FIND_HITS {
                    return Ok(hits);
                }
                m_idx += 1;
            }

            offset += n as u64;
            carry.clear();
            let keep = combined.len().min(overlap);
            carry.extend_from_slice(&combined[combined.len() - keep..]);
        }

        Ok(hits)
    }
}

struct RenderedRow {
    line_idx: u64,
    window: LineWindow,
    shaped: ShapedLine,
    line_number: ShapedLine,
    x_offset_px: f32,
}

#[derive(Default)]
struct ViewLayout {
    bounds: Bounds<Pixels>,
    gutter_width: Pixels,
    char_width: Pixels,
    line_height: Pixels,
    visible_rows: usize,
    rows: Vec<RenderedRow>,
    text_area_left: Pixels,
}

pub(crate) struct LargeFileView {
    resolved_path: PathBuf,
    file_size: u64,
    readonly: bool,
    lexical_kind: Option<LexicalKind>,
    engine: Arc<PagedFileEngine>,
    focus_handle: FocusHandle,
    index_cancel: Arc<AtomicBool>,
    _index_task: Task<()>,
    pending_locate_line: Option<u64>,
    top_line: u64,
    sub_line_px: f32,
    scroll_x: f64,
    cursor: Option<(u64, usize)>,
    anchor: Option<(u64, usize)>,
    selecting: bool,
    vim_pending_g: bool,
    font: gpui::Font,
    font_size: f32,
    line_height_multiplier: f32,
    layout: Arc<RwLock<ViewLayout>>,
    v_scrollbar_dragging: Option<(f32, u64)>,
    h_scrollbar_dragging: Option<(f32, f64)>,
    find_open: bool,
    find_input: Entity<InputState>,
    _find_sub: Subscription,
    find_query: String,
    find_case_insensitive: bool,
    find_regex: bool,
    find_searching: bool,
    find_hits: Vec<LargeFindHit>,
    find_current: Option<usize>,
    find_error: Option<String>,
    find_cancel: Arc<AtomicBool>,
    _find_task: Task<()>,
    goto_open: bool,
    goto_input: Entity<InputState>,
    _goto_sub: Subscription,
    status_notice: Option<(String, Instant)>,
    stale_on_disk: bool,
}

impl Drop for LargeFileView {
    fn drop(&mut self) {
        self.index_cancel.store(true, Ordering::Relaxed);
        self.find_cancel.store(true, Ordering::Relaxed);
    }
}

impl Focusable for LargeFileView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl LargeFileView {
    pub(crate) fn from_engine(
        path: PathBuf,
        resolved_path: PathBuf,
        engine: Arc<PagedFileEngine>,
        file_size: u64,
        readonly: bool,
        font: gpui::Font,
        font_size: f32,
        line_height_multiplier: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lexical_kind = LexicalKind::for_path(&path);
        let focus_handle = cx.focus_handle();
        let index_cancel = Arc::new(AtomicBool::new(false));
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("large_file.find_placeholder")));
        let goto_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("large_file.goto_placeholder")));

        let find_sub = cx.subscribe_in(
            &find_input,
            window,
            |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let next = this.find_input.read(cx).value().to_string();
                    this.set_find_query(next, cx);
                }
                InputEvent::PressEnter {
                    secondary: false,
                    shift,
                } => {
                    if *shift {
                        this.find_prev(cx);
                    } else {
                        this.find_next(cx);
                    }
                }
                _ => {}
            },
        );
        let goto_sub = cx.subscribe_in(
            &goto_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let raw = this.goto_input.read(cx).value().to_string();
                    if let Ok(line) = raw.trim().parse::<u64>() {
                        this.jump_to_line(line.max(1), cx);
                    }
                    this.goto_open = false;
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }
            },
        );

        let mut view = Self {
            resolved_path,
            file_size,
            readonly,
            lexical_kind,
            engine,
            focus_handle,
            index_cancel,
            _index_task: Task::ready(()),
            pending_locate_line: None,
            top_line: 0,
            sub_line_px: 0.0,
            scroll_x: 0.0,
            cursor: Some((0, 0)),
            anchor: None,
            selecting: false,
            vim_pending_g: false,
            font,
            font_size,
            line_height_multiplier,
            layout: Arc::default(),
            v_scrollbar_dragging: None,
            h_scrollbar_dragging: None,
            find_open: false,
            find_input,
            _find_sub: find_sub,
            find_query: String::new(),
            find_case_insensitive: true,
            find_regex: false,
            find_searching: false,
            find_hits: Vec::new(),
            find_current: None,
            find_error: None,
            find_cancel: Arc::new(AtomicBool::new(false)),
            _find_task: Task::ready(()),
            goto_open: false,
            goto_input,
            _goto_sub: goto_sub,
            status_notice: None,
            stale_on_disk: false,
        };
        view.start_indexing(cx);
        view
    }

    pub(super) fn set_font(&mut self, font: gpui::Font, cx: &mut Context<Self>) {
        self.font = font;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn top_line(&self) -> u64 {
        self.top_line
    }

    pub(crate) fn total_lines(&self) -> u64 {
        self.engine.snapshot().total_lines
    }

    pub(crate) fn status_summary(&self) -> (u64, usize, u64, bool, bool) {
        let (line, col) = self.cursor.unwrap_or((self.top_line, 0));
        let snap = self.engine.snapshot();
        (
            line + 1,
            col + 1,
            snap.file_size,
            snap.indexing,
            self.readonly,
        )
    }

    pub(crate) fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.stale_on_disk = true;
        cx.notify();
    }

    fn start_indexing(&mut self, cx: &mut Context<Self>) {
        self.index_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.index_cancel = cancel.clone();
        let engine = self.engine.clone();
        let (tx, rx) = async_channel::bounded::<()>(2);
        cx.background_executor()
            .spawn(async move {
                engine.scan_remaining_background(&cancel, || {
                    _ = tx.try_send(());
                });
                let _ = tx.try_send(());
            })
            .detach();
        self._index_task = cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                if this
                    .update(cx, |this, cx| {
                        if let Some(line) = this.pending_locate_line {
                            this.locate_line(line, cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        match PagedFileEngine::open(&self.resolved_path) {
            Ok(engine) => {
                self.index_cancel.store(true, Ordering::Relaxed);
                self.find_cancel.store(true, Ordering::Relaxed);
                self.engine = engine;
                self.file_size = self.engine.snapshot().file_size;
                self.stale_on_disk = false;
                let max_line = self.engine.snapshot().total_lines.saturating_sub(1);
                self.top_line = self.top_line.min(max_line);
                self.sub_line_px = 0.0;
                if let Some((l, c)) = self.cursor {
                    self.cursor = Some((l.min(max_line), c));
                }
                self.anchor = None;
                self.start_indexing(cx);
                if !self.find_query.is_empty() {
                    let q = self.find_query.clone();
                    self.run_background_find(q, cx);
                }
                cx.notify();
            }
            Err(err) => {
                self.set_notice(format!("{err:#}"), cx);
            }
        }
    }

    pub(crate) fn jump_to_line(&mut self, line_1based: u64, cx: &mut Context<Self>) {
        self.pending_locate_line = None;
        let total = self.engine.snapshot().total_lines.max(1);
        let target = line_1based.saturating_sub(1).min(total - 1);
        self.top_line = target.saturating_sub(2);
        self.sub_line_px = 0.0;
        self.cursor = Some((target, 0));
        self.anchor = None;
        self.scroll_x = 0.0;
        cx.notify();
    }

    pub(super) fn locate_line(&mut self, line: u64, cx: &mut Context<Self>) {
        let index = self.engine.snapshot();
        if index.indexing && line > index.total_lines {
            self.pending_locate_line = Some(line);
        } else {
            self.jump_to_line(line, cx);
        }
    }

    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = true;
        self.goto_open = false;
        self.find_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn set_find_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.find_query == query {
            return;
        }
        self.find_query = query.clone();
        self.run_background_find(query, cx);
    }

    fn run_background_find(&mut self, query: String, cx: &mut Context<Self>) {
        self.find_cancel.store(true, Ordering::Relaxed);
        self.find_error = None;
        self.find_hits.clear();
        self.find_current = None;
        if query.is_empty() {
            self.find_searching = false;
            cx.notify();
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.find_cancel = cancel.clone();
        self.find_searching = true;
        let engine = self.engine.clone();
        let case_insensitive = self.find_case_insensitive;
        let regex_mode = self.find_regex;
        let anchor_line = self.cursor.map_or(self.top_line, |(l, _)| l);
        let task = cx.background_executor().spawn(async move {
            engine.scan_find_on_disk(&query, case_insensitive, regex_mode, &cancel)
        });
        self._find_task = cx.spawn(async move |this, cx| {
            let res = task.await;
            _ = this.update(cx, |view, cx| {
                view.find_searching = false;
                match res {
                    Ok(hits) => {
                        view.find_hits = hits;
                        if !view.find_hits.is_empty() {
                            let ix = view
                                .find_hits
                                .partition_point(|h| h.line < anchor_line)
                                .min(view.find_hits.len() - 1);
                            view.find_current = Some(ix);
                            view.reveal_find_hit(ix);
                        }
                    }
                    Err(err) => {
                        view.find_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(crate) fn find_next(&mut self, cx: &mut Context<Self>) -> Option<LargeFindHit> {
        if self.find_hits.is_empty() {
            return None;
        }
        let next = match self.find_current {
            Some(ix) => (ix + 1) % self.find_hits.len(),
            None => 0,
        };
        self.find_current = Some(next);
        let hit = self.find_hits[next].clone();
        self.reveal_find_hit(next);
        cx.notify();
        Some(hit)
    }

    pub(crate) fn find_prev(&mut self, cx: &mut Context<Self>) -> Option<LargeFindHit> {
        if self.find_hits.is_empty() {
            return None;
        }
        let prev = match self.find_current {
            Some(0) | None => self.find_hits.len() - 1,
            Some(ix) => ix - 1,
        };
        self.find_current = Some(prev);
        let hit = self.find_hits[prev].clone();
        self.reveal_find_hit(prev);
        cx.notify();
        Some(hit)
    }

    fn reveal_find_hit(&mut self, index: usize) {
        let Some(hit) = self.find_hits.get(index) else {
            return;
        };
        let visible = self.layout.read().unwrap().visible_rows.max(1) as u64;
        if hit.line < self.top_line || hit.line >= self.top_line + visible.saturating_sub(2) {
            self.top_line = hit.line.saturating_sub(visible / 3);
            self.sub_line_px = 0.0;
        }
        self.anchor = Some((hit.line, hit.col_byte));
        self.cursor = Some((hit.line, hit.col_byte + hit.byte_len));
        let char_w = f32::from(self.layout.read().unwrap().char_width).max(7.0) as f64;
        let hit_x = hit.col_byte as f64 * char_w;
        let view_w = f32::from(self.layout.read().unwrap().bounds.size.width) as f64;
        if hit_x > self.scroll_x + view_w * 0.7 || hit_x < self.scroll_x {
            self.scroll_x = (hit_x - view_w * 0.25).max(0.0);
        }
    }

    fn set_notice(&mut self, msg: String, cx: &mut Context<Self>) {
        self.status_notice = Some((msg, Instant::now()));
        cx.notify();
    }

    pub(crate) fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(a), Some(b)) = (self.anchor, self.cursor) else {
            return false;
        };
        if a == b {
            return false;
        }
        match self.engine.read_range_for_copy(a.0, a.1, b.0, b.1) {
            Ok((text, capped)) => {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    if capped {
                        self.set_notice(t!("large_file.copy_capped").to_string(), cx);
                    }
                    return true;
                }
            }
            Err(err) => {
                self.set_notice(format!("{err:#}"), cx);
            }
        }
        false
    }

    fn clamp_scroll(&mut self) {
        let total = self.engine.snapshot().total_lines.max(1);
        let max_top = total.saturating_sub(1);
        if self.top_line > max_top {
            self.top_line = max_top;
            self.sub_line_px = 0.0;
        }
        if self.scroll_x < 0.0 {
            self.scroll_x = 0.0;
        }
    }

    fn scroll_by_pixels(&mut self, delta_x: f64, delta_y: f64) {
        let lh = f32::from(self.layout.read().unwrap().line_height).max(18.0) as f64;
        let current_px = self.top_line as f64 * lh + self.sub_line_px as f64;
        let total = self.engine.snapshot().total_lines.max(1);
        let max_px = (total.saturating_sub(1) as f64) * lh;
        let next_px = (current_px - delta_y).clamp(0.0, max_px);
        self.top_line = (next_px / lh).floor() as u64;
        self.sub_line_px = (next_px - self.top_line as f64 * lh) as f32;
        self.scroll_x = (self.scroll_x - delta_x).max(0.0);
        self.clamp_scroll();
    }

    fn move_cursor_lines(&mut self, delta: i64, extend_selection: bool) {
        let cur = self.cursor.unwrap_or((self.top_line, 0));
        if extend_selection && self.anchor.is_none() {
            self.anchor = Some(cur);
        } else if !extend_selection {
            self.anchor = None;
        }
        let total = self.engine.snapshot().total_lines.max(1);
        let next_line = if delta < 0 {
            cur.0.saturating_sub(delta.unsigned_abs())
        } else {
            (cur.0 + delta as u64).min(total - 1)
        };
        self.cursor = Some((next_line, cur.1));
        let vis = self.layout.read().unwrap().visible_rows.max(1) as u64;
        if next_line < self.top_line {
            self.top_line = next_line;
            self.sub_line_px = 0.0;
        } else if next_line >= self.top_line + vis.saturating_sub(1) {
            self.top_line = next_line.saturating_sub(vis.saturating_sub(2));
            self.sub_line_px = 0.0;
        }
    }

    fn position_to_line_col(&self, pos: Point<Pixels>) -> Option<(u64, usize)> {
        let layout = self.layout.read().unwrap();
        let rel_y = f32::from(pos.y - layout.bounds.top()) + self.sub_line_px;
        let lh = f32::from(layout.line_height).max(18.0);
        let row_idx = (rel_y / lh).floor().max(0.0) as usize;
        let rendered = layout.rows.get(row_idx)?;
        let local_x = (pos.x - layout.text_area_left - px(rendered.x_offset_px)).max(px(0.));
        let byte_in_win = rendered.shaped.closest_index_for_x(local_x);
        Some((
            rendered.line_idx,
            rendered.window.window_start_byte + byte_in_win,
        ))
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let m = &event.keystroke.modifiers;
        let ctrl_or_cmd = if cfg!(target_os = "macos") {
            m.platform
        } else {
            m.control
        };

        if super::shortcuts::matches("editor.find", &event.keystroke, cx) {
            self.open_find(window, cx);
            return;
        }
        if super::shortcuts::matches("large_file.go_to_line", &event.keystroke, cx) {
            self.open_goto(window, cx);
            return;
        }
        if super::shortcuts::matches("editor.copy", &event.keystroke, cx) {
            self.copy_selection(cx);
            return;
        }
        if key == "escape" && (self.find_open || self.goto_open || self.anchor.is_some()) {
            self.find_open = false;
            self.goto_open = false;
            self.anchor = None;
            self.focus_handle.focus(window, cx);
            cx.notify();
            return;
        }
        if super::shortcuts::matches("large_file.refresh", &event.keystroke, cx) {
            self.reload(cx);
            return;
        }

        let vis = self.layout.read().unwrap().visible_rows.max(1) as i64;
        let step_x = 80.0;
        let shift = m.shift;
        match key {
            "up" | "k" if !ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.move_cursor_lines(-1, shift);
            }
            "down" | "j" if !ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.move_cursor_lines(1, shift);
            }
            "left" | "h" if !ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.scroll_x = (self.scroll_x - step_x).max(0.0);
                if let Some((l, c)) = self.cursor {
                    self.cursor = Some((l, c.saturating_sub(1)));
                }
            }
            "right" | "l" if !ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.scroll_x += step_x;
                if let Some((l, c)) = self.cursor {
                    self.cursor = Some((l, c + 1));
                }
            }
            "pageup" => {
                self.vim_pending_g = false;
                self.move_cursor_lines(-vis.max(1), shift);
            }
            "pagedown" => {
                self.vim_pending_g = false;
                self.move_cursor_lines(vis.max(1), shift);
            }
            "u" if m.control => {
                self.vim_pending_g = false;
                self.move_cursor_lines(-(vis / 2).max(1), false);
            }
            "d" if m.control => {
                self.vim_pending_g = false;
                self.move_cursor_lines((vis / 2).max(1), false);
            }
            "home" | "0" if !ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.scroll_x = 0.0;
                if let Some((l, _)) = self.cursor {
                    self.cursor = Some((l, 0));
                }
            }
            "home" if ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.jump_to_line(1, cx);
                return;
            }
            "end" if ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.jump_to_line(self.total_lines(), cx);
                return;
            }
            "g" if !shift && !ctrl_or_cmd => {
                if self.vim_pending_g {
                    self.vim_pending_g = false;
                    self.jump_to_line(1, cx);
                    return;
                } else {
                    self.vim_pending_g = true;
                }
            }
            "g" if shift && !ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.jump_to_line(self.total_lines(), cx);
                return;
            }
            "n" if !ctrl_or_cmd && !self.find_hits.is_empty() => {
                self.vim_pending_g = false;
                if shift {
                    self.find_prev(cx);
                } else {
                    self.find_next(cx);
                }
                return;
            }
            ":" if !ctrl_or_cmd => {
                self.vim_pending_g = false;
                self.open_goto(window, cx);
                return;
            }
            _ => {
                self.vim_pending_g = false;
                return;
            }
        }
        cx.notify();
    }

    pub(super) fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_open = true;
        self.find_open = false;
        self.goto_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }
}

struct LargeFileViewportElement {
    view: Entity<LargeFileView>,
}

impl IntoElement for LargeFileViewportElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for LargeFileViewportElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some("large-file-viewport-element".into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = gpui::relative(1.0).into();
        style.flex_grow = 1.0;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let view = self.view.read(cx);
        let font = &view.font;
        let font_size = px(view.font_size);
        let line_height = (font_size * view.line_height_multiplier).max(px(16.));
        let char_width = {
            let shaped = window.text_system().shape_line(
                "0".into(),
                font_size,
                &[TextRun {
                    len: 1,
                    font: font.clone(),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            );
            shaped.width.max(px(6.))
        };
        let snap = view.engine.snapshot();
        let digits = snap.total_lines.max(1).ilog10() as usize + 1;
        let gutter_width = char_width * (digits.max(4) + 2) as f32 + px(12.);
        let text_area_left = bounds.left() + gutter_width;
        let visible_rows = (f32::from(bounds.size.height) / f32::from(line_height))
            .ceil()
            .max(1.0) as usize
            + 1;

        let cw = f32::from(char_width).max(6.0) as f64;
        let viewport_text_w =
            (f32::from(bounds.size.width - gutter_width - SCROLLBAR_WIDTH)).max(120.0) as f64;
        let win_start = ((view.scroll_x / cw).floor().max(0.0) as usize)
            .saturating_sub(HORIZONTAL_OVERSCAN_BYTES);
        let win_bytes =
            ((viewport_text_w / cw).ceil().max(40.0) as usize) + HORIZONTAL_OVERSCAN_BYTES * 2;

        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let highlight_theme = cx.theme().highlight_theme.clone();
        let lexical_kind = view.lexical_kind;

        let mut rows = Vec::with_capacity(visible_rows);
        for row_off in 0..visible_rows {
            let line_idx = view.top_line + row_off as u64;
            let Ok(Some(win)) = view.engine.read_line_window(line_idx, win_start, win_bytes) else {
                break;
            };
            if win.truncated_on_disk {
                // Handled silently per read; banner reload remains available.
            }
            let x_offset_px = (win.window_start_byte as f64 * cw) as f32;
            let line_runs = if let Some(kind) = lexical_kind {
                let toks = tokenize_line_slice(kind, &win.text, win.starts_mid_line);
                let mut runs = Vec::new();
                let mut cursor = 0usize;
                for (r, capture) in toks {
                    if cursor < r.start {
                        runs.push(TextRun {
                            len: r.start - cursor,
                            font: font.clone(),
                            color: fg,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        });
                    }
                    let color = highlight_theme
                        .style(capture)
                        .and_then(|s| s.color)
                        .unwrap_or(fg);
                    if r.start < r.end {
                        runs.push(TextRun {
                            len: r.end - r.start,
                            font: font.clone(),
                            color,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        });
                    }
                    cursor = r.end;
                }
                if cursor < win.text.len() {
                    runs.push(TextRun {
                        len: win.text.len() - cursor,
                        font: font.clone(),
                        color: fg,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    });
                }
                if runs.is_empty() {
                    vec![TextRun {
                        len: 0,
                        font: font.clone(),
                        color: fg,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }]
                } else {
                    runs
                }
            } else {
                vec![TextRun {
                    len: win.text.len(),
                    font: font.clone(),
                    color: fg,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }]
            };

            let shaped = window.text_system().shape_line(
                win.text.clone().into(),
                font_size,
                &line_runs,
                None,
            );
            let num_text = format!("{}", line_idx + 1);
            let line_number = window.text_system().shape_line(
                num_text.clone().into(),
                font_size,
                &[TextRun {
                    len: num_text.len(),
                    font: font.clone(),
                    color: muted,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            );
            rows.push(RenderedRow {
                line_idx,
                window: win,
                shaped,
                line_number,
                x_offset_px,
            });
        }

        let mut layout = view.layout.write().unwrap();
        layout.bounds = bounds;
        layout.gutter_width = gutter_width;
        layout.char_width = char_width;
        layout.line_height = line_height;
        layout.visible_rows = visible_rows;
        layout.rows = rows;
        layout.text_area_left = text_area_left;

        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (
            top_line,
            scroll_x_f64,
            scroll_x,
            sub_line_px,
            cursor,
            anchor,
            find_hits,
            find_current,
            snap,
            layout_arc,
        ) = {
            let view = self.view.read(cx);
            (
                view.top_line,
                view.scroll_x,
                view.scroll_x as f32,
                view.sub_line_px,
                view.cursor,
                view.anchor,
                view.find_hits.clone(),
                view.find_current,
                view.engine.snapshot(),
                view.layout.clone(),
            )
        };
        let bg = cx.theme().background;
        let gutter_bg = bg;
        let row_bg = cx.theme().secondary.opacity(0.35);
        let selection_bg = cx.theme().selection;
        let border = cx.theme().border;
        let accent = cx.theme().primary;
        let thumb_color = cx.theme().muted_foreground.opacity(0.45);
        let layout = layout_arc.read().unwrap();
        let lh = layout.line_height;
        let cw = f32::from(layout.char_width).max(6.0);

        window.paint_quad(fill(bounds, bg));
        let text_clip = Bounds::from_corners(
            point(layout.text_area_left, bounds.top()),
            point(
                bounds.right() - SCROLLBAR_WIDTH,
                bounds.bottom() - SCROLLBAR_WIDTH,
            ),
        );

        let sel_range = anchor
            .zip(cursor)
            .map(|(a, b)| if a <= b { (a, b) } else { (b, a) });

        window.with_content_mask(Some(gpui::ContentMask { bounds: text_clip }), |window| {
            for (ix, row) in layout.rows.iter().enumerate() {
                let y = bounds.top() + px(ix as f32 * f32::from(lh) - sub_line_px);
                if y + lh < bounds.top() || y > bounds.bottom() {
                    continue;
                }
                if cursor.is_some_and(|(cl, _)| cl == row.line_idx) {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(layout.text_area_left, y),
                            size(text_clip.size.width, lh),
                        ),
                        row_bg,
                    ));
                }

                // Selection highlight for visible rows.
                if let Some((s, e)) = sel_range
                    && s != e
                    && row.line_idx >= s.0
                    && row.line_idx <= e.0
                {
                    let line_s = if row.line_idx == s.0 { s.1 } else { 0 };
                    let line_e = if row.line_idx == e.0 {
                        e.1
                    } else {
                        row.window.line_byte_len as usize + 1
                    };
                    let win_s = row.window.window_start_byte;
                    let win_e = win_s + row.window.text.len();
                    let lo = line_s.max(win_s).min(win_e);
                    let hi = line_e.max(win_s).min(win_e);
                    if lo < hi || (row.line_idx < e.0 && line_e > win_e) {
                        let x1 = layout.text_area_left
                            + px(row.x_offset_px - scroll_x)
                            + row.shaped.x_for_index(lo - win_s);
                        let x2 = if row.line_idx < e.0 && line_e > win_e {
                            text_clip.right()
                        } else {
                            layout.text_area_left
                                + px(row.x_offset_px - scroll_x)
                                + row.shaped.x_for_index(hi - win_s)
                        };
                        if x2 > x1 {
                            window.paint_quad(fill(
                                Bounds::new(point(x1, y), size((x2 - x1).max(px(2.)), lh)),
                                selection_bg,
                            ));
                        }
                    }
                }

                // Visible Find highlights on this row.
                if !find_hits.is_empty() {
                    let mut hit_i = find_hits.partition_point(|h| h.line < row.line_idx);
                    while let Some(hit) = find_hits.get(hit_i) {
                        if hit.line != row.line_idx {
                            break;
                        }
                        let is_cur = find_current == Some(hit_i);
                        let color = if is_cur {
                            accent.opacity(0.45)
                        } else {
                            accent.opacity(0.22)
                        };
                        let win_s = row.window.window_start_byte;
                        let win_e = win_s + row.window.text.len();
                        let lo = hit.col_byte.clamp(win_s, win_e);
                        let hi = (hit.col_byte + hit.byte_len).clamp(win_s, win_e);
                        if lo < hi {
                            let x1 = layout.text_area_left
                                + px(row.x_offset_px - scroll_x)
                                + row.shaped.x_for_index(lo - win_s);
                            let x2 = layout.text_area_left
                                + px(row.x_offset_px - scroll_x)
                                + row.shaped.x_for_index(hi - win_s);
                            window.paint_quad(fill(
                                Bounds::new(point(x1, y), size((x2 - x1).max(px(2.)), lh)),
                                color,
                            ));
                        }
                        hit_i += 1;
                    }
                }

                let text_origin = point(layout.text_area_left + px(row.x_offset_px - scroll_x), y);
                _ = row
                    .shaped
                    .paint(text_origin, lh, TextAlign::Left, None, window, cx);
            }
        });

        // Paint gutter & line numbers above horizontally scrolled text.
        let gutter_bounds =
            Bounds::new(bounds.origin, size(layout.gutter_width, bounds.size.height));
        window.paint_quad(fill(gutter_bounds, gutter_bg));
        window.paint_quad(fill(
            Bounds::new(
                point(gutter_bounds.right() - px(1.), bounds.top()),
                size(px(1.), bounds.size.height),
            ),
            border,
        ));
        window.with_content_mask(
            Some(gpui::ContentMask {
                bounds: gutter_bounds,
            }),
            |window| {
                for (ix, row) in layout.rows.iter().enumerate() {
                    let y = bounds.top() + px(ix as f32 * f32::from(lh) - sub_line_px);
                    let x = gutter_bounds.right() - px(8.) - row.line_number.width;
                    _ = row
                        .line_number
                        .paint(point(x, y), lh, TextAlign::Left, None, window, cx);
                }
            },
        );

        // Paint vertical & horizontal scrollbar thumbs using f64 precision.
        let track_h = (f32::from(bounds.size.height - SCROLLBAR_WIDTH)).max(1.0) as f64;
        if snap.total_lines > 1 {
            let max_top = (snap.total_lines - 1) as f64;
            let ratio = (top_line as f64 / max_top).clamp(0.0, 1.0);
            let thumb_h = ((layout.visible_rows as f64 / snap.total_lines as f64) * track_h)
                .clamp(MIN_THUMB_PX, track_h);
            let thumb_y = bounds.top() + px((ratio * (track_h - thumb_h)) as f32);
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.right() - SCROLLBAR_WIDTH + px(2.), thumb_y),
                    size(SCROLLBAR_WIDTH - px(4.), px(thumb_h as f32)),
                ),
                thumb_color,
            ));
        }

        let max_line_px = (snap.max_line_bytes as f64) * (cw as f64);
        let track_w = f32::from(text_clip.size.width).max(1.0) as f64;
        if max_line_px > track_w {
            let max_sx = (max_line_px - track_w).max(1.0);
            let ratio = (scroll_x_f64 / max_sx).clamp(0.0, 1.0);
            let thumb_w = ((track_w / max_line_px) * track_w).clamp(MIN_THUMB_PX, track_w);
            let thumb_x = text_clip.left() + px((ratio * (track_w - thumb_w)) as f32);
            window.paint_quad(fill(
                Bounds::new(
                    point(thumb_x, bounds.bottom() - SCROLLBAR_WIDTH + px(2.)),
                    size(px(thumb_w as f32), SCROLLBAR_WIDTH - px(4.)),
                ),
                thumb_color,
            ));
        }
    }
}

impl Render for LargeFileView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snap = self.engine.snapshot();
        let size_label = format_binary_size(snap.file_size);
        let progress = if snap.indexing {
            let pct = if snap.file_size > 0 {
                ((snap.indexed_bytes as f64 / snap.file_size as f64) * 100.0).min(99.9)
            } else {
                100.0
            };
            Some(
                t!(
                    "large_file.indexing",
                    percent = format!("{pct:.0}"),
                    lines = snap.total_lines.to_string()
                )
                .to_string(),
            )
        } else {
            Some(
                t!(
                    "large_file.lines_ready",
                    lines = snap.total_lines.to_string()
                )
                .to_string(),
            )
        };
        let notice = self
            .status_notice
            .as_ref()
            .filter(|(_, ts)| ts.elapsed() < Duration::from_secs(4))
            .map(|(msg, _)| msg.clone());

        let theme = cx.theme();
        let border = theme.border;
        let secondary = theme.secondary;
        let muted = theme.muted_foreground;
        let warning = theme.warning;

        v_flex()
            .id("large-file-viewer")
            .key_context("LargeFile")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .child(
                h_flex()
                    .w_full()
                    .h(px(30.))
                    .px_3()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .bg(secondary.opacity(0.45))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(warning)
                                    .child(t!("large_file.banner")),
                            )
                            .child(div().text_xs().text_color(muted).child(size_label))
                            .when_some(progress, |row, msg| {
                                row.child(div().text_xs().text_color(muted).child(msg))
                            })
                            .when(self.stale_on_disk, |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .text_color(warning)
                                        .child(t!("large_file.changed_on_disk")),
                                )
                            })
                            .when_some(notice, |row, msg| {
                                row.child(div().text_xs().text_color(muted).child(msg))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("large-file-find-btn")
                                    .ghost()
                                    .xsmall()
                                    .label(t!("large_file.find_button"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_find(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("large-file-goto-btn")
                                    .ghost()
                                    .xsmall()
                                    .label(t!("large_file.goto_button"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.goto_open = !this.goto_open;
                                        this.find_open = false;
                                        if this.goto_open {
                                            this.goto_input
                                                .update(cx, |input, cx| input.focus(window, cx));
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("large-file-reload-btn")
                                    .ghost()
                                    .xsmall()
                                    .label(t!("large_file.reload_button"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reload(cx);
                                    })),
                            ),
                    ),
            )
            .when(self.find_open, |col| {
                let match_label = if self.find_searching {
                    t!("large_file.searching").to_string()
                } else if let Some(err) = &self.find_error {
                    err.clone()
                } else if let Some(cur) = self.find_current {
                    format!("{}/{}", cur + 1, self.find_hits.len())
                } else if !self.find_query.is_empty() {
                    "0/0".into()
                } else {
                    String::new()
                };
                col.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(secondary.opacity(0.3))
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div().w(px(260.)).child(
                                Input::new(&self.find_input)
                                    .xsmall()
                                    .bg(search_field_background(cx)),
                            ),
                        )
                        .child(
                            Button::new("large-file-case-btn")
                                .ghost()
                                .xsmall()
                                .label("Aa")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.find_case_insensitive = !this.find_case_insensitive;
                                    let q = this.find_query.clone();
                                    this.run_background_find(q, cx);
                                })),
                        )
                        .child(
                            Button::new("large-file-regex-btn")
                                .ghost()
                                .xsmall()
                                .label(".*")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.find_regex = !this.find_regex;
                                    let q = this.find_query.clone();
                                    this.run_background_find(q, cx);
                                })),
                        )
                        .child(
                            Button::new("large-file-prev-hit")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ArrowUp)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.find_prev(cx);
                                })),
                        )
                        .child(
                            Button::new("large-file-next-hit")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ArrowDown)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.find_next(cx);
                                })),
                        )
                        .child(div().text_xs().text_color(muted).child(match_label))
                        .child(div().flex_1())
                        .child(
                            Button::new("large-file-find-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.find_open = false;
                                    this.focus_handle.focus(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(self.goto_open, |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(secondary.opacity(0.3))
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .w(px(180.))
                                .child(Input::new(&self.goto_input).xsmall()),
                        )
                        .child(
                            Button::new("large-file-goto-go")
                                .ghost()
                                .xsmall()
                                .label(t!("large_file.goto_submit"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let raw = this.goto_input.read(cx).value().to_string();
                                    if let Ok(line) = raw.trim().parse::<u64>() {
                                        this.jump_to_line(line.max(1), cx);
                                    }
                                    this.goto_open = false;
                                    this.focus_handle.focus(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .id("large-file-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                        let lh = f32::from(this.layout.read().unwrap().line_height).max(18.0);
                        let delta = event.delta.pixel_delta(px(lh));
                        this.scroll_by_pixels(f32::from(delta.x) as f64, f32::from(delta.y) as f64);
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            let bounds = this.layout.read().unwrap().bounds;
                            let track_w = bounds.size.width;
                            let track_h = bounds.size.height;
                            if event.position.x >= bounds.right() - SCROLLBAR_WIDTH {
                                this.v_scrollbar_dragging =
                                    Some((f32::from(event.position.y), this.top_line));
                                let total = this.engine.snapshot().total_lines.max(1);
                                let rel = ((f32::from(event.position.y - bounds.top()))
                                    / f32::from((track_h - SCROLLBAR_WIDTH).max(px(1.))))
                                .clamp(0.0, 1.0) as f64;
                                this.top_line = ((total - 1) as f64 * rel).round() as u64;
                                this.sub_line_px = 0.0;
                                cx.notify();
                                return;
                            }
                            if event.position.y >= bounds.bottom() - SCROLLBAR_WIDTH {
                                this.h_scrollbar_dragging =
                                    Some((f32::from(event.position.x), this.scroll_x));
                                let snap = this.engine.snapshot();
                                let cw = f32::from(this.layout.read().unwrap().char_width).max(6.0)
                                    as f64;
                                let max_x = ((snap.max_line_bytes as f64) * cw
                                    - f32::from(track_w) as f64)
                                    .max(0.0);
                                let rel = ((f32::from(event.position.x - bounds.left()))
                                    / f32::from((track_w - SCROLLBAR_WIDTH).max(px(1.))))
                                .clamp(0.0, 1.0) as f64;
                                this.scroll_x = max_x * rel;
                                cx.notify();
                                return;
                            }
                            if let Some(pos) = this.position_to_line_col(event.position) {
                                if event.modifiers.shift {
                                    if this.anchor.is_none() {
                                        this.anchor = this.cursor;
                                    }
                                    this.cursor = Some(pos);
                                } else {
                                    this.anchor = Some(pos);
                                    this.cursor = Some(pos);
                                }
                                this.selecting = true;
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if let Some((start_y, _)) = this.v_scrollbar_dragging {
                            let bounds = this.layout.read().unwrap().bounds;
                            let _ = start_y;
                            let total = this.engine.snapshot().total_lines.max(1);
                            let rel = ((f32::from(event.position.y - bounds.top()))
                                / f32::from((bounds.size.height - SCROLLBAR_WIDTH).max(px(1.))))
                            .clamp(0.0, 1.0) as f64;
                            this.top_line = ((total - 1) as f64 * rel).round() as u64;
                            this.sub_line_px = 0.0;
                            cx.notify();
                            return;
                        }
                        if this.h_scrollbar_dragging.is_some() {
                            let bounds = this.layout.read().unwrap().bounds;
                            let snap = this.engine.snapshot();
                            let cw =
                                f32::from(this.layout.read().unwrap().char_width).max(6.0) as f64;
                            let max_x = ((snap.max_line_bytes as f64) * cw
                                - f32::from(bounds.size.width) as f64)
                                .max(0.0);
                            let rel = ((f32::from(event.position.x - bounds.left()))
                                / f32::from((bounds.size.width - SCROLLBAR_WIDTH).max(px(1.))))
                            .clamp(0.0, 1.0) as f64;
                            this.scroll_x = max_x * rel;
                            cx.notify();
                            return;
                        }
                        if this.selecting
                            && let Some(pos) = this.position_to_line_col(event.position)
                        {
                            this.cursor = Some(pos);
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.selecting = false;
                            this.v_scrollbar_dragging = None;
                            this.h_scrollbar_dragging = None;
                        }),
                    )
                    .child(LargeFileViewportElement { view: cx.entity() }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    #[test]
    fn paged_engine_indexes_large_line_counts_and_slices_ultra_long_lines() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        {
            let mut w = io::BufWriter::new(temp.as_file());
            for i in 0..2500 {
                writeln!(w, "line-{i:04}: payload value={i}").unwrap();
            }
            w.flush().unwrap();
        }
        let engine = PagedFileEngine::open(temp.path()).unwrap();
        let cancel = AtomicBool::new(false);
        engine.scan_remaining_background(&cancel, || {});
        let snap = engine.snapshot();
        assert!(!snap.indexing);
        assert_eq!(snap.total_lines, 2501);

        let w0 = engine.read_line_window(0, 0, 200).unwrap().unwrap();
        assert!(w0.text.starts_with("line-0000: payload"));
        let w2499 = engine.read_line_window(2499, 0, 200).unwrap().unwrap();
        assert_eq!(w2499.text, "line-2499: payload value=2499");
        let mid = engine.read_line_window(2499, 11, 7).unwrap().unwrap();
        assert_eq!(mid.text, "payload");
    }

    #[test]
    fn paged_engine_tolerates_invalid_utf8_and_truncation_without_panic() {
        let mut temp = tempfile::NamedTempFile::new().unwrap();
        temp.write_all(b"valid prefix \xff\xfe invalid\nsecond line\n")
            .unwrap();
        temp.flush().unwrap();
        let engine = PagedFileEngine::open(temp.path()).unwrap();
        let cancel = AtomicBool::new(false);
        engine.scan_remaining_background(&cancel, || {});

        let row0 = engine.read_line_window(0, 0, 128).unwrap().unwrap();
        assert!(row0.text.contains("valid prefix"));
        assert!(row0.text.contains('\u{FFFD}'));

        // Truncate file on disk after open; reading beyond EOF never panics or SIGBUSes.
        temp.as_file().set_len(5).unwrap();
        let truncated = engine.read_line_window(1, 0, 128).unwrap();
        // Either cached block or EOF; must return Ok without crashing.
        let _ = truncated;
    }

    #[test]
    fn paged_engine_finds_matches_on_disk() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        {
            let mut w = io::BufWriter::new(temp.as_file());
            for i in 0..300 {
                writeln!(w, "{{\"ix\":{i},\"tag\":\"alpha\"}}").unwrap();
            }
            writeln!(w, "{{\"ix\":999,\"tag\":\"NEEDLE_TARGET\"}}").unwrap();
            w.flush().unwrap();
        }
        let engine = PagedFileEngine::open(temp.path()).unwrap();
        let cancel = AtomicBool::new(false);
        engine.scan_remaining_background(&cancel, || {});
        let hits = engine
            .scan_find_on_disk("NEEDLE_TARGET", false, false, &cancel)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 300);

        let (copied, capped) = engine
            .read_range_for_copy(
                300,
                hits[0].col_byte,
                300,
                hits[0].col_byte + hits[0].byte_len,
            )
            .unwrap();
        assert_eq!(copied, "NEEDLE_TARGET");
        assert!(!capped);
    }

    fn pump_frame(visual: &mut gpui::VisualTestContext) {
        visual.executor().advance_clock(Duration::from_millis(20));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }

    fn wait_for(
        visual: &mut gpui::VisualTestContext,
        mut ready: impl FnMut(&mut gpui::VisualTestContext) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            pump_frame(visual);
            if ready(visual) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for workspace condition"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn markdown_long_paragraph_keeps_highlights_in_scrolled_wrap_rows() -> anyhow::Result<()> {
        use gpui::{TestAppContext, TestDispatcher, UnderlineStyle};
        use gpui_base::input::RopeExt as _;
        use gpui_component::{Root, Theme, highlighter::HighlightTheme};

        use crate::{
            config::ConfigFile,
            repository::{Location, Store},
            workspace::{Workspace, WorkspaceView},
        };

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let path = Path::new("guide.mkd");
        let sentence = "这是一行包含中文和标点的示例。";
        let source = format!(
            "# Guide\n\n**{}中间标记{}**\n",
            sentence.repeat(480),
            sentence.repeat(480)
        );
        let middle = source.find("中间标记").unwrap();
        std::fs::write(root.join(path), &source)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut owner = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let workspace = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            owner = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        let owner = owner.unwrap();
        visual.simulate_resize(size(px(1080.), px(550.)));
        visual.update(|window, cx| {
            window.activate_window();
            owner.update(cx, |workspace, cx| {
                workspace.open_repository(
                    Location {
                        root,
                        file: Some(path.to_owned()),
                    },
                    window,
                    cx,
                )
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| owner.read(cx).files.contains_key(path))
        });
        let editor = visual.update(|window, cx| {
            let file = &owner.read(cx).files[path];
            assert!(file.large_file);
            let editor = file.editor.clone();
            let mut theme = (*HighlightTheme::default_dark()).clone();
            theme
                .style
                .syntax
                .emphasis_strong
                .as_mut()
                .unwrap()
                .underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(gpui::red()),
                ..Default::default()
            });
            Theme::global_mut(cx).highlight_theme = Arc::new(theme);
            window.refresh();
            editor.update(cx, |editor, cx| {
                assert_eq!(editor.language_name().as_str(), "markdown");
                editor.set_soft_wrap(true, window, cx);
                editor.set_cursor_position(editor.text().offset_to_position(middle), window, cx);
            });
            editor
        });
        wait_for(visual, |visual| {
            visual.update(|window, cx| {
                let state = editor.read(cx);
                if state.scroll_offset().y >= -px(500.) {
                    return false;
                }
                let Some(marker) = state.range_to_bounds(&(middle..middle + "中".len())) else {
                    return false;
                };
                window.painted_underlines().iter().any(|underline| {
                    let y = px(underline.bounds.origin.y.0 / window.scale_factor());
                    underline.color == gpui::red() && (marker.top()..marker.bottom()).contains(&y)
                })
            })
        });
        Ok(())
    }

    fn percentile_ms(samples: &mut [Duration], num: usize, den: usize) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        samples.sort_unstable();
        let idx = ((samples.len() - 1) * num) / den;
        samples[idx].as_secs_f64() * 1000.0
    }

    #[test]
    fn tier2_long_line_and_8mib_json_edit_save_search_and_wrap() -> anyhow::Result<()> {
        use gpui::{TestAppContext, TestDispatcher};
        use gpui_component::Root;

        use crate::{
            config::ConfigFile,
            repository::{Document, Location, Store},
            workspace::{SaveFile, ToggleWrap, Workspace, WorkspaceView},
        };

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        std::fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );

        let long_small_rel = Path::new("long-line.json");
        let long_small = format!("{{\"k\":\"{}\"}}", "x".repeat(25_000));
        std::fs::write(root.join(long_small_rel), &long_small)?;

        let huge_json_rel = Path::new("prof-ime.json");
        let item = r#"{"name":"input","cat":"ime","ph":"X","ts":123456,"dur":42},"#;
        let repeats = (8 * 1024 * 1024) / item.len() + 1;
        let mut huge_json = String::with_capacity(repeats * item.len() + 32);
        huge_json.push('[');
        for _ in 0..repeats {
            huge_json.push_str(item);
        }
        huge_json.push_str(r#"{"name":"NEEDLE_EVENT","ts":999}]"#);
        std::fs::write(root.join(huge_json_rel), &huge_json)?;

        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1080.), px(720.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(long_small_rel.to_owned()),
                    },
                    window,
                    cx,
                )
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| workspace.read(cx).files.contains_key(long_small_rel))
        });
        visual.update(|_, cx| {
            let file = &workspace.read(cx).files[long_small_rel];
            assert!(file.large_file);
            assert!(!file.wrap_may_lag);
            assert!(file.server_project.is_none());
            assert!(!file.wrap);
        });

        // Open 8 MiB single-line JSON.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(huge_json_rel.to_path_buf(), false, window, cx);
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| workspace.read(cx).files.contains_key(huge_json_rel))
        });
        pump_frame(visual);

        let editor = visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let file = &ws.files[huge_json_rel];
            assert!(file.large_file);
            assert!(file.wrap_may_lag);
            assert!(!file.wrap);
            assert!(file.server_project.is_none());
            assert!(!file.is_dirty());
            file.editor.clone()
        });
        assert!(visual.debug_bounds("status-file-large").is_some());

        // Edit at offset 0 and save cleanly via streaming rope save.
        visual.update(|window, cx| {
            editor.update(cx, |ed, cx| {
                ed.focus(window, cx);
                ed.edit_ranges(&[(0..0, "/*ok*/".to_owned())], window, cx);
            });
        });
        pump_frame(visual);
        visual.update(|window, cx| {
            assert!(workspace.read(cx).files[huge_json_rel].is_dirty());
            workspace.update(cx, |this, cx| this.save(&SaveFile, window, cx));
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| !workspace.read(cx).files[huge_json_rel].is_dirty())
        });
        let saved_doc = Document::read_local(&root.join(huge_json_rel))?;
        let saved_str = saved_doc.into_text();
        assert!(saved_str.starts_with("/*ok*/["));
        assert!(saved_str.ends_with(r#"{"name":"NEEDLE_EVENT","ts":999}]"#));

        // Async search finds the trailing needle in the 8 MiB single line.
        visual.update(|_, cx| {
            editor.update(cx, |ed, cx| {
                ed.set_find_query("NEEDLE_EVENT", false, Default::default(), cx);
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| {
                let s = editor.read(cx).search_session();
                !s.is_searching() && s.matcher.len() == 1
            })
        });

        // Soft-wrap toggle works on the 8 MiB single line without hanging.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.toggle_wrap(&ToggleWrap, window, cx));
        });
        pump_frame(visual);
        visual.update(|_, cx| {
            assert!(workspace.read(cx).files[huge_json_rel].wrap);
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.toggle_wrap(&ToggleWrap, window, cx));
        });
        pump_frame(visual);
        visual.update(|_, cx| {
            assert!(!workspace.read(cx).files[huge_json_rel].wrap);
        });
        Ok(())
    }

    #[test]
    fn tier3_paged_viewer_ui_scroll_goto_find_and_copy() -> anyhow::Result<()> {
        use gpui::{TestAppContext, TestDispatcher};
        use gpui_component::Root;

        use crate::{
            config::ConfigFile,
            repository::{Location, MAX_EDITABLE_LOCAL_FILE_BYTES, Store},
            workspace::{Workspace, WorkspaceView},
        };

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        std::fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );

        let huge_log_rel = Path::new("massive.log");
        {
            let file = File::create(root.join(huge_log_rel))?;
            {
                let mut w = io::BufWriter::new(&file);
                for i in 0..300 {
                    writeln!(w, "2026-12-01T08:00:00Z INFO row={i} status=ok")?;
                }
                writeln!(w, "2026-12-01T08:01:00Z ERROR needle=HIT_301")?;
                for i in 301..600 {
                    writeln!(w, "2026-12-01T08:02:00Z DEBUG row={i}")?;
                }
                w.flush()?;
            }
            file.set_len(MAX_EDITABLE_LOCAL_FILE_BYTES + 4096)?;
        }

        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1080.), px(720.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(huge_log_rel.to_owned()),
                    },
                    window,
                    cx,
                )
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| workspace.read(cx).large_files.contains_key(huge_log_rel))
        });
        pump_frame(visual);

        let large_view = visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert!(!ws.files.contains_key(huge_log_rel));
            ws.large_files[huge_log_rel].clone()
        });

        wait_for(visual, |visual| {
            visual.update(|_, cx| !large_view.read(cx).engine.snapshot().indexing)
        });

        visual.update(|_, cx| {
            large_view.update(cx, |view, cx| {
                view.jump_to_line(301, cx);
                assert!(view.top_line() <= 300);
                view.set_find_query("HIT_301".to_owned(), cx);
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| !large_view.read(cx).find_searching)
        });
        visual.update(|_, cx| {
            large_view.update(cx, |view, cx| {
                let hit = view.find_next(cx).expect("hit");
                assert_eq!(hit.line, 300);
                assert!(view.copy_selection(cx));
                view.reload(cx);
            });
        });
        pump_frame(visual);
        Ok(())
    }

    #[test]
    #[ignore]
    fn large_file_editor_benchmark() -> anyhow::Result<()> {
        use gpui::{TestAppContext, TestDispatcher};
        use gpui_component::Root;

        use crate::{
            config::ConfigFile,
            repository::{Location, Store},
            workspace::{ToggleWrap, Workspace, WorkspaceView},
        };

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("bench");
        std::fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );

        // 1) 8 MiB single-line minified JSON
        let json_rel = Path::new("prof-ime.json");
        let item = r#"{"name":"Frame","cat":"ime","ph":"X","ts":1000,"dur":42,"args":{"n":1}},"#;
        let rep8 = (8 * 1024 * 1024) / item.len() + 1;
        let mut s8 = String::with_capacity(rep8 * item.len() + 64);
        s8.push('[');
        for _ in 0..rep8 {
            s8.push_str(item);
        }
        s8.push_str(r#"{"name":"TAIL_NEEDLE"}]"#);
        std::fs::write(root.join(json_rel), &s8)?;

        // 2) 64 MiB multi-line log
        let log64_rel = Path::new("app-64m.log");
        {
            let f = File::create(root.join(log64_rel))?;
            let mut w = io::BufWriter::new(f);
            let line =
                "2026-12-01T08:00:00.123Z INFO worker-12 processed request_id=98765 in 4ms\n";
            for _ in 0..((64 * 1024 * 1024) / line.len()) {
                w.write_all(line.as_bytes())?;
            }
            w.write_all(b"2026-12-01T09:00:00.000Z ERROR FINAL_BENCH_NEEDLE\n")?;
            w.flush()?;
        }

        // 3) 256 MiB Tier 3 log
        let log256_rel = Path::new("huge-256m.log");
        {
            let f = File::create(root.join(log256_rel))?;
            let mut w = io::BufWriter::new(f);
            let line = "2026-12-01T08:00:00.123Z DEBUG stream event payload=abcdef0123456789\n";
            for _ in 0..((256 * 1024 * 1024) / line.len()) {
                w.write_all(line.as_bytes())?;
            }
            w.write_all(b"2026-12-01T10:00:00.000Z FATAL TIER3_EOF_NEEDLE\n")?;
            w.flush()?;
        }

        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1280.), px(800.)));

        let t0 = Instant::now();
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(json_rel.to_owned()),
                    },
                    window,
                    cx,
                )
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| workspace.read(cx).files.contains_key(json_rel))
        });
        pump_frame(visual);
        let json_open_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let ed8 = visual.update(|_, cx| workspace.read(cx).files[json_rel].editor.clone());
        let mut hscroll_frames = Vec::with_capacity(40);
        for i in 0..40 {
            let tf = Instant::now();
            visual.update(|_, cx| {
                ed8.update(cx, |ed, cx| {
                    ed.set_scroll_offset(point(px(-(i as f32 * 4000.0)), px(0.)), cx);
                });
            });
            pump_frame(visual);
            hscroll_frames.push(tf.elapsed());
        }
        let json_hscroll_p95 = percentile_ms(&mut hscroll_frames, 95, 100);

        let mut edit_frames = Vec::with_capacity(20);
        for i in 0..20 {
            let tf = Instant::now();
            visual.update(|window, cx| {
                ed8.update(cx, |ed, cx| {
                    ed.edit_ranges(&[(i..i, "a".to_owned())], window, cx);
                });
            });
            pump_frame(visual);
            edit_frames.push(tf.elapsed());
        }
        let json_edit_p95 = percentile_ms(&mut edit_frames, 95, 100);

        let tw = Instant::now();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.toggle_wrap(&ToggleWrap, window, cx));
        });
        pump_frame(visual);
        let json_wrap_ms = tw.elapsed().as_secs_f64() * 1000.0;

        let t64 = Instant::now();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(log64_rel.to_path_buf(), false, window, cx)
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| workspace.read(cx).files.contains_key(log64_rel))
        });
        pump_frame(visual);
        let log64_open_ms = t64.elapsed().as_secs_f64() * 1000.0;

        let t256 = Instant::now();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(log256_rel.to_path_buf(), false, window, cx)
            });
        });
        wait_for(visual, |visual| {
            visual.update(|_, cx| workspace.read(cx).large_files.contains_key(log256_rel))
        });
        pump_frame(visual);
        let log256_first_paint_ms = t256.elapsed().as_secs_f64() * 1000.0;
        let view256 = visual.update(|_, cx| workspace.read(cx).large_files[log256_rel].clone());
        wait_for(visual, |visual| {
            visual.update(|_, cx| !view256.read(cx).engine.snapshot().indexing)
        });
        let log256_indexed_ms = t256.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "[BENCH] 8MiB JSON open={json_open_ms:.1}ms hscroll_p95={json_hscroll_p95:.2}ms edit_p95={json_edit_p95:.2}ms wrap_first_frame={json_wrap_ms:.1}ms | 64MiB log open={log64_open_ms:.1}ms | 256MiB first_paint={log256_first_paint_ms:.1}ms full_index={log256_indexed_ms:.1}ms"
        );
        assert!(json_hscroll_p95 < 50.0);
        assert!(json_edit_p95 < 50.0);
        assert!(log256_first_paint_ms < 200.0);
        Ok(())
    }

    #[test]
    fn compute_wrap_may_lag_distinguishes_fast_and_slow_large_files() {
        use gpui_base::input::Rope;

        use crate::{repository::Document, workspace::compute_wrap_may_lag};

        let mut doc = Document::untitled();
        let small_rope = Rope::from("hello\n");
        assert!(!compute_wrap_may_lag(false, &doc, &small_rope));

        // 500 KiB pure-ASCII single-line Tier 2 file stays fast to wrap.
        let ascii_500k = "a".repeat(500 * 1024);
        let rope_500k = Rope::from(ascii_500k.as_str());
        doc.large_file = true;
        doc.max_line_bytes = ascii_500k.len();
        doc.longest_row = 0;
        assert!(!compute_wrap_may_lag(true, &doc, &rope_500k));

        // > 2 MiB pure-ASCII single-line file warns on soft wrap.
        let ascii_3m = "a".repeat(3 * 1024 * 1024);
        let rope_3m = Rope::from(ascii_3m.as_str());
        doc.max_line_bytes = ascii_3m.len();
        doc.longest_row = 0;
        assert!(compute_wrap_may_lag(true, &doc, &rope_3m));

        // > 20,000-byte single-line file containing non-ASCII falls back to measured wrap and warns.
        let cjk_long_line = format!("{}你好", "x".repeat(25_000));
        let rope_cjk_line = Rope::from(cjk_long_line.as_str());
        doc.max_line_bytes = cjk_long_line.len();
        doc.longest_row = 0;
        assert!(compute_wrap_may_lag(true, &doc, &rope_cjk_line));

        // > 2 MiB multi-line file containing non-ASCII text also warns on soft wrap.
        let mut multiline_cjk = String::from("前缀你好\n");
        multiline_cjk.push_str(&"line\n".repeat(500 * 1024));
        let rope_multiline_cjk = Rope::from(multiline_cjk.as_str());
        doc.max_line_bytes = 12;
        doc.longest_row = 0;
        assert!(compute_wrap_may_lag(true, &doc, &rope_multiline_cjk));
    }
}
