use std::fs;
use std::path::Path;

pub const DEFAULT_MAX_LINES: usize = 2000;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024; // 50 KiB

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadSlice {
    pub content: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub truncated: bool,
    pub notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailSlice {
    pub content: String,
    pub total_lines: usize,
    pub shown_lines: usize,
    pub truncated: bool,
}

/// Pi-style head truncation for `read`: 1-based `offset`, capped by both line
/// count and byte budget, returning an actionable continuation hint when truncated.
pub fn slice_head(
    raw: &str,
    offset_1based: Option<usize>,
    limit_lines: Option<usize>,
    max_bytes: usize,
) -> HeadSlice {
    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();
    if total_lines == 0 {
        return HeadSlice {
            content: String::new(),
            start_line: 1,
            end_line: 0,
            total_lines: 0,
            truncated: false,
            notice: None,
        };
    }

    let start_idx = offset_1based.unwrap_or(1).saturating_sub(1);
    if start_idx >= total_lines {
        return HeadSlice {
            content: String::new(),
            start_line: start_idx + 1,
            end_line: start_idx,
            total_lines,
            truncated: false,
            notice: Some(format!(
                "[Offset {} is past end of file ({total_lines} lines total).]",
                start_idx + 1
            )),
        };
    }

    let line_cap = limit_lines.unwrap_or(DEFAULT_MAX_LINES).max(1);
    let mut out = String::new();
    let mut shown = 0usize;
    let mut hit_byte_limit = false;

    for line in lines.iter().skip(start_idx).take(line_cap) {
        let extra = if shown == 0 {
            line.len()
        } else {
            line.len() + 1
        };
        if shown > 0 && out.len() + extra > max_bytes {
            hit_byte_limit = true;
            break;
        }
        if shown > 0 {
            out.push('\n');
        }
        if shown == 0 && line.len() > max_bytes {
            let cut = floor_char_boundary(line, max_bytes);
            out.push_str(&line[..cut]);
            shown += 1;
            hit_byte_limit = true;
            break;
        }
        out.push_str(line);
        shown += 1;
    }

    let start_line = start_idx + 1;
    let end_line = start_idx + shown;
    let truncated = end_line < total_lines || hit_byte_limit;
    let notice = if truncated {
        let next_offset = end_line + 1;
        Some(format!(
            "Use offset={next_offset} to continue."
        ))
    } else {
        None
    };

    HeadSlice {
        content: out,
        start_line,
        end_line,
        total_lines,
        truncated,
        notice,
    }
}

/// Pi-style tail truncation for `bash`: keeps the newest lines within both
/// line and byte limits.
pub fn slice_tail(raw: &str, max_lines: usize, max_bytes: usize) -> TailSlice {
    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();
    if total_lines == 0 {
        return TailSlice {
            content: String::new(),
            total_lines: 0,
            shown_lines: 0,
            truncated: false,
        };
    }

    let mut kept: Vec<&str> = Vec::new();
    let mut bytes = 0usize;
    let mut hit_cap = false;

    for line in lines.iter().rev() {
        if kept.len() >= max_lines {
            hit_cap = true;
            break;
        }
        let extra = if kept.is_empty() {
            line.len()
        } else {
            line.len() + 1
        };
        if !kept.is_empty() && bytes + extra > max_bytes {
            hit_cap = true;
            break;
        }
        if kept.is_empty() && line.len() > max_bytes {
            let start = ceil_char_boundary(line, line.len() - max_bytes);
            kept.push(&line[start..]);
            hit_cap = true;
            break;
        }
        bytes += extra;
        kept.push(line);
    }

    kept.reverse();
    let shown_lines = kept.len();
    TailSlice {
        content: kept.join("\n"),
        total_lines,
        shown_lines,
        truncated: hit_cap || shown_lines < total_lines,
    }
}

pub fn read_tail_from_file(
    path: &Path,
    max_lines: usize,
    max_bytes: usize,
) -> Result<TailSlice, &'static str> {
    let bytes = fs::read(path).map_err(|_| "Task log could not be read")?;
    Ok(slice_tail(
        &String::from_utf8_lossy(&bytes),
        max_lines,
        max_bytes,
    ))
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}
