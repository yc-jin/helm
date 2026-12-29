//! Unified query parser & matcher for in-session find and cross-session transcript search.
//! Supports multi-term AND (`foo bar`), quoted exact phrases (`"exact phrase"`),
//! exclusion terms (`-noise`, `-"bad phrase"`), optional case sensitivity, and item-kind scope.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchScope {
    #[default]
    All,
    Talk,
    Tool,
    Thinking,
}

impl SearchScope {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).unwrap_or("all").to_ascii_lowercase().as_str() {
            "talk" | "chat" | "dialog" => Self::Talk,
            "tool" | "tools" | "command" => Self::Tool,
            "thinking" | "thought" => Self::Thinking,
            _ => Self::All,
        }
    }

    pub fn matches_kind(self, kind: &str) -> bool {
        match self {
            Self::All => true,
            Self::Talk => matches!(kind, "user" | "assistant"),
            Self::Tool => matches!(kind, "tool" | "command"),
            Self::Thinking => kind == "thinking",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuerySpec {
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
    pub case_sensitive: bool,
    pub scope: SearchScope,
    raw_phrase: Option<String>,
}

fn normalize_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{3000}'
}

fn normalize_term(raw: &str, case_sensitive: bool) -> String {
    let trimmed = raw.trim_matches(normalize_space);
    if case_sensitive {
        trimmed.to_owned()
    } else {
        trimmed.to_lowercase()
    }
}

impl QuerySpec {
    pub fn parse(raw: &str, case_sensitive: bool, scope: SearchScope) -> Option<Self> {
        let trimmed = raw.trim_matches(normalize_space);
        if trimmed.is_empty() || trimmed.encode_utf16().count() > 160 {
            return None;
        }
        let mut includes = Vec::new();
        let mut excludes = Vec::new();
        let chars: Vec<char> = trimmed.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            while i < chars.len() && normalize_space(chars[i]) {
                i += 1;
            }
            if i >= chars.len() {
                break;
            }
            let mut negated = false;
            if chars[i] == '-' && i + 1 < chars.len() && !normalize_space(chars[i + 1]) {
                negated = true;
                i += 1;
            }
            let mut token = String::new();
            if i < chars.len() && (chars[i] == '"' || chars[i] == '“') {
                let close = if chars[i] == '“' { '”' } else { '"' };
                i += 1;
                while i < chars.len() && chars[i] != close && chars[i] != '"' {
                    token.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() && (chars[i] == close || chars[i] == '"') {
                    i += 1;
                }
            } else {
                while i < chars.len() && !normalize_space(chars[i]) {
                    token.push(chars[i]);
                    i += 1;
                }
            }
            let norm = normalize_term(&token, case_sensitive);
            if norm.is_empty() {
                continue;
            }
            if negated {
                if !excludes.contains(&norm) && excludes.len() < 12 {
                    excludes.push(norm);
                }
            } else if !includes.contains(&norm) && includes.len() < 12 {
                includes.push(norm);
            }
        }
        if includes.is_empty() {
            return None;
        }
        let raw_phrase = (excludes.is_empty() && !trimmed.contains('"') && includes.len() >= 2)
            .then(|| normalize_term(trimmed, case_sensitive));
        Some(Self {
            includes,
            excludes,
            case_sensitive,
            scope,
            raw_phrase,
        })
    }

    /// Evaluates `haystack` against all includes (AND) and excludes (NOT).
    /// When an unquoted multi-word query with no excludes matches contiguously, prefers the
    /// exact contiguous phrase span and count before falling back to multi-term AND.
    /// Returns `(total_hit_count, first_match_byte_range)` in `haystack`.
    pub fn evaluate(&self, haystack: &str) -> (usize, Option<(usize, usize)>) {
        if haystack.is_empty() {
            return (0, None);
        }
        let owned_lower;
        let target: &str = if self.case_sensitive {
            haystack
        } else if haystack.is_ascii() {
            owned_lower = haystack.to_ascii_lowercase();
            &owned_lower
        } else {
            owned_lower = haystack.to_lowercase();
            &owned_lower
        };
        for ex in &self.excludes {
            if target.contains(ex.as_str()) {
                return (0, None);
            }
        }
        let mut total = 0usize;
        let mut first_pos: Option<(usize, usize)> = None;
        if let Some(ref phrase) = self.raw_phrase {
            let mut offset = 0usize;
            while let Some(rel) = target[offset..].find(phrase.as_str()) {
                let start = offset + rel;
                let end = start + phrase.len();
                if first_pos.is_none() {
                    first_pos = Some((start, end));
                }
                total += 1;
                offset = end;
            }
        }
        if total == 0 {
            for inc in &self.includes {
                let mut count = 0usize;
                let mut offset = 0usize;
                while let Some(rel) = target[offset..].find(inc.as_str()) {
                    let start = offset + rel;
                    let end = start + inc.len();
                    if first_pos.is_none_or(|(best, _)| start < best) {
                        first_pos = Some((start, end));
                    }
                    count += 1;
                    offset = end;
                }
                if count == 0 {
                    return (0, None);
                }
                total += count;
            }
        }
        // Map byte range back safely onto `haystack` (exact for ASCII and same-length Unicode,
        // graceful fallback to char boundary when Unicode casefolding shifts byte lengths).
        let mapped = first_pos.map(|(s, e)| {
            if self.case_sensitive || target.len() == haystack.len() {
                let s_safe = clamp_char_boundary(haystack, s);
                let e_safe = clamp_char_boundary(haystack, e).max(s_safe);
                (s_safe, e_safe)
            } else {
                // Count chars before `s` and inside `s..e` to slice original haystack cleanly.
                let char_start = target[..s].chars().count();
                let char_len = target[s..e].chars().count().max(1);
                let b_start = haystack
                    .char_indices()
                    .nth(char_start)
                    .map(|(idx, _)| idx)
                    .unwrap_or(0);
                let b_end = haystack
                    .char_indices()
                    .nth(char_start + char_len)
                    .map(|(idx, _)| idx)
                    .unwrap_or(haystack.len());
                (b_start, b_end)
            }
        });
        (total, mapped)
    }

    /// Returns prefilter substrings (the longest required term) for quick raw-file rejection.
    pub fn primary_prefilter(&self) -> &str {
        self.includes
            .iter()
            .max_by_key(|t| t.len())
            .map(String::as_str)
            .unwrap_or("")
    }

    /// Builds an FTS5 MATCH expression for candidate recall when possible.
    /// Uses prefix matching (`"tok"*`) on alphanumeric words for substring-start parity
    /// and double-quoted CJK bigrams matching `expand_cjk_for_fts`.
    /// Returns `None` if any required term cannot be reliably recalled by FTS5,
    /// letting the caller fall back seamlessly to streaming scans.
    pub fn fts5_match_expr(&self) -> Option<String> {
        let mut clauses: Vec<String> = Vec::new();
        for term in &self.includes {
            let tokens = tokenize_for_fts(term);
            if tokens.is_empty() {
                return None;
            }
            for tok in tokens {
                let escaped = tok.replace('"', "\"\"");
                let is_cjk_tok = tok.chars().any(is_cjk);
                if is_cjk_tok {
                    clauses.push(format!("\"{escaped}\""));
                } else {
                    clauses.push(format!("\"{escaped}\"*"));
                }
            }
        }
        if clauses.is_empty() {
            return None;
        }
        Some(clauses.join(" AND "))
    }
}

fn clamp_char_boundary(s: &str, mut byte_idx: usize) -> usize {
    byte_idx = byte_idx.min(s.len());
    while byte_idx > 0 && !s.is_char_boundary(byte_idx) {
        byte_idx -= 1;
    }
    byte_idx
}

pub fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

/// Tokenizes a query term into ASCII/alphanumeric words plus CJK bigrams matching `expand_cjk_for_fts`.
pub fn tokenize_for_fts(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if buf.len() >= 2 {
            out.push(buf.to_lowercase());
        }
        buf.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.len() >= 2 {
            for w in run.windows(2) {
                let mut bg = String::with_capacity(8);
                bg.push(w[0]);
                bg.push(w[1]);
                out.push(bg);
            }
        }
        run.clear();
    };

    for ch in text.chars() {
        if is_cjk(ch) {
            flush_ascii(&mut ascii_buf, &mut out);
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut out);
            ascii_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut out);
            flush_cjk(&mut cjk_run, &mut out);
        }
    }
    flush_ascii(&mut ascii_buf, &mut out);
    flush_cjk(&mut cjk_run, &mut out);
    out
}

/// Appends space-separated CJK bigrams and separated ASCII/alphanumeric runs to raw text so
/// SQLite FTS5 `unicode61` indexes mixed CJK+Latin terms (e.g. `修复qoder报错`) cleanly.
pub fn expand_cjk_for_fts(text: &str) -> String {
    let mut has_cjk = false;
    for ch in text.chars() {
        if is_cjk(ch) {
            has_cjk = true;
            break;
        }
    }
    if !has_cjk {
        return text.replace('\u{001f}', " ");
    }
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    out.push_str(&text.replace('\u{001f}', " "));
    out.push('\n');
    let mut cjk_run: Vec<char> = Vec::new();
    let mut alnum_run = String::new();
    let flush_cjk = |run: &mut Vec<char>, out: &mut String| {
        if run.len() >= 2 {
            for w in run.windows(2) {
                out.push(w[0]);
                out.push(w[1]);
                out.push(' ');
            }
        }
        run.clear();
    };
    let flush_alnum = |buf: &mut String, out: &mut String| {
        if buf.len() >= 2 {
            out.push_str(buf);
            out.push(' ');
        }
        buf.clear();
    };
    for ch in text.chars() {
        if is_cjk(ch) {
            flush_alnum(&mut alnum_run, &mut out);
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut out);
            alnum_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut out);
            flush_alnum(&mut alnum_run, &mut out);
        }
    }
    flush_cjk(&mut cjk_run, &mut out);
    flush_alnum(&mut alnum_run, &mut out);
    out
}

/// Extracts `(before, match, after)` context around `byte_start..byte_end` with clean ellipsis,
/// stopping at `\u{001f}` tool-field boundaries so snippets never bleed across unrelated fields.
pub fn extract_snippet(text: &str, byte_start: usize, byte_end: usize) -> (String, String, String) {
    let s = clamp_char_boundary(text, byte_start);
    let e = clamp_char_boundary(text, byte_end).max(s);
    let field_start = text[..s].rfind('\u{001f}').map(|i| i + 1).unwrap_or(0);
    let field_end = text[e..]
        .find('\u{001f}')
        .map(|rel| e + rel)
        .unwrap_or(text.len());
    let before_chars: Vec<char> = text[field_start..s].chars().collect();
    let before_cut = before_chars.len().saturating_sub(36);
    let before_raw: String = before_chars[before_cut..].iter().collect();
    let before_clean = collapse_ws(&before_raw);
    let before = format!(
        "{}{}",
        if before_cut > 0 { "…" } else { "" },
        before_clean.trim_start()
    );

    let matched = collapse_ws(&text[s..e]);

    let after_chars: Vec<char> = text[e..field_end].chars().collect();
    let after_take = after_chars.len().min(72);
    let after_raw: String = after_chars[..after_take].iter().collect();
    let after_clean = collapse_ws(&after_raw);
    let after = format!(
        "{}{}",
        after_clean.trim_end(),
        if after_take < after_chars.len() { "…" } else { "" }
    );
    (before, matched, after)
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() || ch == '\u{001f}' || ch == '\u{feff}' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_evaluates_multi_term_phrase_and_excludes() {
        let q = QuerySpec::parse(r#"qoder "collector error" -timeout"#, false, SearchScope::All)
            .expect("valid query");
        assert_eq!(q.includes, vec!["qoder", "collector error"]);
        assert_eq!(q.excludes, vec!["timeout"]);

        let (cnt, pos) = q.evaluate("Qoder returned Collector Error on scan");
        assert_eq!(cnt, 2);
        assert!(pos.is_some());

        let (cnt_ex, _) = q.evaluate("Qoder collector error after timeout");
        assert_eq!(cnt_ex, 0);

        let (cnt_missing, _) = q.evaluate("Qoder healthy");
        assert_eq!(cnt_missing, 0);
    }

    #[test]
    fn handles_cjk_bigrams_and_scope_matching() {
        let q = QuerySpec::parse("工作树 冲突 -演示", false, SearchScope::Tool).expect("cjk query");
        assert!(q.scope.matches_kind("tool"));
        assert!(!q.scope.matches_kind("user"));
        let expr = q.fts5_match_expr().expect("fts expr");
        assert!(expr.contains("\"工作\"") && expr.contains("\"作树\"") && expr.contains("\"冲突\""));
        let (cnt, range) = q.evaluate("检测工作树存在冲突文件");
        assert_eq!(cnt, 2);
        let (s, e) = range.unwrap();
        let (before, m, after) = extract_snippet("检测工作树存在冲突文件", s, e);
        assert!(!m.is_empty());
        assert!(before.contains("检测"));
        assert!(after.contains("冲突"));
    }

    #[test]
    fn rejects_empty_or_exclude_only_queries() {
        assert!(QuerySpec::parse("   ", false, SearchScope::All).is_none());
        assert!(QuerySpec::parse("-onlyexclude", false, SearchScope::All).is_none());
    }

    #[test]
    fn expands_mixed_cjk_latin_and_uses_prefix_fts_for_latin() {
        let expanded = expand_cjk_for_fts("修复qoder报错worktree");
        assert!(expanded.contains("修复"));
        assert!(expanded.contains("qoder"));
        assert!(expanded.contains("报错"));
        assert!(expanded.contains("worktree"));
        let q = QuerySpec::parse("qoder work", false, SearchScope::All).unwrap();
        let expr = q.fts5_match_expr().unwrap();
        assert_eq!(expr, "\"qoder\"* AND \"work\"*");
    }
}
