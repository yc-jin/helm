use crate::{
    policy::{self, Audit},
    transcript_documents,
    transcript_events::{self, RowEvents},
    transcript_lines::{self, JsonlReader, SourceEpoch},
    transcript_marks::prefix,
    transcript_model::{
        jsonl_file_name, path_name, placed_subagents, stamp_of, ReaderError, TranscriptControl,
    },
    transcript_more,
    transcript_plan::Plan,
};
pub use crate::transcript_model::{valid_id, Decode, Format, MAX_FILE};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

const MAX_HEADERS: usize = 5000;
const HEAD: usize = 64 * 1024;
const MAX_SUBAGENTS: usize = 4096;
const MAX_PATH_HINTS: usize = 512;
const MAX_ROOT_LIST_CACHE: usize = 64;
const MAX_SUBAGENT_DIR_CACHE: usize = 128;
const ROOT_LIST_TTL_SECS: u64 = 30;

#[derive(Clone)]
struct PathHint {
    path: PathBuf,
    dir_epochs: Vec<(PathBuf, Option<i64>)>,
}

#[derive(Clone)]
struct RootListEntry {
    listed_at: std::time::Instant,
    root_mtime: Option<i64>,
    files: Vec<PathBuf>,
}

#[derive(Clone)]
struct SubagentDirCache {
    listed_at: std::time::Instant,
    dir_mtime: Option<i64>,
    by_session: HashMap<String, Vec<PathBuf>>,
}

static PATH_HINT_CACHE: LazyLock<Mutex<HashMap<(Format, String, Vec<String>), PathHint>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static ROOT_LIST_CACHE: LazyLock<Mutex<HashMap<(Format, String), RootListEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static SUBAGENT_DIR_CACHE: LazyLock<Mutex<HashMap<(Format, PathBuf), SubagentDirCache>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn clear_source_caches() {
    if let Ok(mut guard) = PATH_HINT_CACHE.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = ROOT_LIST_CACHE.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = SUBAGENT_DIR_CACHE.lock() {
        guard.clear();
    }
}

fn root_watch_dir(format: Format, root: &str) -> PathBuf {
    if format == Format::Continue {
        if let Some(sessions) = Path::new(root)
            .parent()
            .and_then(Path::parent)
            .map(|p| p.join("sessions"))
        {
            return sessions;
        }
    }
    PathBuf::from(root)
}

fn cached_format_list(format: Format, root: &str, force_refresh: bool) -> Vec<PathBuf> {
    // DeepSeek creates multi-generation files (`gen2.jsonl`) inside nested session folders
    // without bumping top-level root mtime; always walk fresh so newer generations are never stale.
    if format == Format::DeepSeek {
        return format.list(root);
    }
    let watch_dir = root_watch_dir(format, root);
    let root_mtime = dir_mtime_ms(&watch_dir);
    let key = (format, root.to_owned());
    if !force_refresh {
        if let Ok(guard) = ROOT_LIST_CACHE.lock() {
            if let Some(entry) = guard.get(&key) {
                if entry.listed_at.elapsed().as_secs() < ROOT_LIST_TTL_SECS
                    && entry.root_mtime == root_mtime
                {
                    return entry.files.clone();
                }
            }
        }
    }
    let files = format.list(root);
    if let Ok(mut guard) = ROOT_LIST_CACHE.lock() {
        if guard.len() >= MAX_ROOT_LIST_CACHE {
            guard.clear();
        }
        guard.insert(
            key,
            RootListEntry {
                listed_at: std::time::Instant::now(),
                root_mtime,
                files: files.clone(),
            },
        );
    }
    files
}

fn dir_mtime_ms(dir: &Path) -> Option<i64> {
    let meta = fs::metadata(dir).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as i64)
}

fn record_path_hint(format: Format, id: &str, roots: &[String], path: &Path) {
    let mut dirs: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
    if let Some(parent) = path.parent() {
        let mut cur = Some(parent);
        let mut depth = 0usize;
        while let Some(d) = cur {
            if !dirs.iter().any(|existing| existing == d) {
                dirs.push(d.to_path_buf());
            }
            if roots.iter().any(|r| Path::new(r) == d) || depth >= 4 {
                break;
            }
            cur = d.parent();
            depth += 1;
        }
    }
    let dir_epochs: Vec<(PathBuf, Option<i64>)> = dirs
        .into_iter()
        .map(|d| {
            let m = dir_mtime_ms(&d);
            (d, m)
        })
        .collect();
    if let Ok(mut guard) = PATH_HINT_CACHE.lock() {
        if guard.len() >= MAX_PATH_HINTS {
            guard.clear();
        }
        guard.insert(
            (format, id.to_owned(), roots.to_vec()),
            PathHint {
                path: path.to_path_buf(),
                dir_epochs,
            },
        );
    }
}

fn lookup_path_hint(format: Format, id: &str, roots: &[String]) -> Option<PathHint> {
    PATH_HINT_CACHE
        .lock()
        .ok()?
        .get(&(format, id.to_owned(), roots.to_vec()))
        .cloned()
}

pub struct Source {
    pub path: PathBuf,
    pub epoch: Option<SourceEpoch>,
    pub decode: Decode,
    pub side: Option<String>,
    pub rows: Option<Vec<Value>>,
    pub plan: Option<Plan>,
}

impl Source {
    pub fn row(&self, row: &Value) -> RowEvents {
        match self.decode {
            Decode::Codex { events } => transcript_events::codex(row, events),
            Decode::Claude { embedded } => {
                transcript_events::claude(row, self.side.as_deref(), embedded)
            }
            Decode::Qoder { embedded } => {
                transcript_events::qoder(row, self.side.as_deref(), embedded)
            }
            Decode::Copilot => transcript_more::copilot(row),
            Decode::WorkBuddy => transcript_more::workbuddy(row, Some(&self.path)),
            Decode::Cursor => transcript_more::cursor(row, self.side.as_deref(), Some(&self.path)),
            Decode::OpenFamily(format) => {
                transcript_documents::open_message(row, format.name(), self.side.as_deref())
            }
            Decode::Cline(format) => transcript_documents::cline(row, format.name()),
            Decode::Continue => transcript_documents::continue_message(row),
            Decode::Gemini => transcript_documents::gemini(row),
            Decode::Pi => transcript_documents::pi(row),
            Decode::Qwen => transcript_documents::qwen(row),
            Decode::DeepSeek => transcript_documents::deepseek(row, Some(&self.path)),
            Decode::Kimi => transcript_more::kimi(row, None),
            Decode::Antigravity => transcript_more::antigravity(row, None, None, Some(&self.path)),
            Decode::Batch2(format) => transcript_events::batch2(row, format.name()),
        }
    }

    pub fn open(&self) -> Result<JsonlReader, ReaderError> {
        let reader = open_jsonl(&self.path)?;
        if Some(reader.epoch()) != self.epoch {
            return Err(ReaderError::Changed);
        }
        Ok(reader)
    }

    pub fn exists_unchanged(&self) -> bool {
        self.path.as_os_str().is_empty() || transcript_lines::epoch(&self.path).ok() == self.epoch
    }
}

fn open_jsonl(path: &Path) -> Result<JsonlReader, ReaderError> {
    if path.extension().is_some_and(|suffix| suffix == "zstd" || suffix == "zst") {
        Ok(JsonlReader::open_compressed(path, MAX_FILE)?)
    } else {
        Ok(JsonlReader::open(path, MAX_FILE)?)
    }
}

fn header_matches(file: &Path, format: Format, id: &str) -> bool {
    if format == Format::DeepSeek {
        let Ok(mut reader) = open_jsonl(file) else {
            return false;
        };
        let mut found = false;
        let checked = reader.visit(|_, _, row| {
            found = row.is_some_and(|row| row["id"] == id);
            ControlFlow::Break(())
        });
        return checked.is_ok() && found;
    }
    if format == Format::Gemini {
        return gemini_id(file).as_deref() == Some(id);
    }
    if format == Format::Mistral {
        if file.file_name().is_some_and(|name| name == "meta.json") {
            return false;
        }
        let Some(parent_dir) = file.parent() else {
            return false;
        };
        let session_dir = if parent_dir.file_name().is_some_and(|n| n == "journal") {
            match parent_dir.parent() {
                Some(dir) => dir,
                None => return false,
            }
        } else {
            parent_dir
        };
        let meta_path = session_dir.join("meta.json");
        if crate::fs_safe::check_ancestors_no_reparse(&meta_path).is_ok() {
            if let Ok(bytes) = policy::read_bytes(&meta_path.to_string_lossy(), &mut Audit::new()) {
                if bytes.len() <= 1024 * 1024 {
                    if let Ok(doc) = serde_json::from_slice::<Value>(&bytes) {
                        if doc["session_id"].as_str() == Some(id) {
                            return true;
                        }
                    }
                }
            }
        }
        return false;
    }
    let Ok(mut reader) = open_jsonl(file) else {
        return false;
    };
    let Ok(head) = reader.read_prefix(HEAD) else {
        return false;
    };
    if memchr::memmem::find(&head, id.as_bytes()).is_none() {
        return false;
    }
    head.split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_str::<Value>(&String::from_utf8_lossy(line)).ok())
        .any(|row| match format {
            Format::Codex => row["type"] == "session_meta" && row["payload"]["id"] == id,
            Format::Claude
            | Format::Qoder
            | Format::WorkBuddy
            | Format::Qwen
            | Format::Droid
            | Format::CommandCode
            | Format::Muse => row["sessionId"] == id,
            Format::Amp => row["id"] == id || row["sessionId"] == id,
            Format::Pi => row["id"] == id,
            _ => false,
        })
}

fn extract_sibling_session_ids(file: &Path) -> Vec<String> {
    let Ok(mut reader) = open_jsonl(file) else {
        return Vec::new();
    };
    let Ok(head) = reader.read_prefix(HEAD) else {
        return Vec::new();
    };
    if memchr::memmem::find(&head, b"\"sessionId\"").is_none() {
        return Vec::new();
    }
    let mut ids = Vec::new();
    for line in head.split(|byte| *byte == b'\n') {
        if memchr::memmem::find(line, b"\"sessionId\"").is_none() {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<Value>(&String::from_utf8_lossy(line)) {
            if let Some(sid) = row["sessionId"].as_str().filter(|s| !s.is_empty()) {
                if !ids.iter().any(|existing: &String| existing == sid) {
                    ids.push(sid.to_owned());
                }
            }
        }
    }
    ids
}

fn gemini_id(file: &Path) -> Option<String> {
    use std::sync::LazyLock;
    static ID: LazyLock<Option<regex::Regex>> =
        LazyLock::new(|| regex::Regex::new(r#""sessionId"\s*:\s*"([A-Za-z0-9_-]{1,128})""#).ok());
    let mut reader = JsonlReader::open(file, MAX_FILE).ok()?;
    let bytes = reader.read_prefix(HEAD).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(ID.as_ref()?.captures(&text)?.get(1)?.as_str().to_owned())
}

fn by_name(file: &Path, format: Format, id: &str) -> bool {
    if !matches!(format, Format::Codex | Format::Claude) {
        return format.file_id(file) == Some(id);
    }
    let stem = path_name(file);
    stem == id
        || matches!(format, Format::Codex)
            && stem
                .strip_suffix(id)
                .is_some_and(|prefix| prefix.ends_with('-') || prefix.ends_with('_'))
}



pub fn file_index(
    format: Format,
    roots: &[String],
    control: &TranscriptControl<'_>,
) -> Result<HashMap<String, PathBuf>, ReaderError> {
    let mut index = HashMap::<String, (PathBuf, (bool, u64))>::new();
    for root in roots {
        control.check()?;
        for file in format.list(root) {
            control.check()?;
            let id = if format == Format::Gemini {
                gemini_id(&file)
            } else if format == Format::Mistral {
                if file.file_name().is_some_and(|n| n == "meta.json") {
                    continue;
                }
                let parent_dir = file.parent();
                let session_dir = parent_dir.and_then(|d| {
                    if d.file_name().is_some_and(|n| n == "journal") {
                        d.parent()
                    } else {
                        Some(d)
                    }
                });
                let meta_sid = session_dir.and_then(|dir| {
                    let meta_path = dir.join("meta.json");
                    if crate::fs_safe::check_ancestors_no_reparse(&meta_path).is_err() {
                        return None;
                    }
                    let bytes = policy::read_bytes(&meta_path.to_string_lossy(), &mut Audit::new()).ok()?;
                    if bytes.len() > 1024 * 1024 {
                        return None;
                    }
                    let doc: Value = serde_json::from_slice(&bytes).ok()?;
                    doc["session_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
                });
                meta_sid.or_else(|| format.file_id(&file).map(str::to_owned))
            } else {
                format.file_id(&file).map(str::to_owned)
            };
            let Some(id) = id else {
                continue;
            };
            let Some(epoch) = transcript_lines::epoch(&file).ok() else {
                continue;
            };
            let rank = if format == Format::Antigravity {
                (full_antigravity(&file), 0)
            } else if format == Format::DeepSeek {
                (false, version(&file))
            } else if format == Format::Gemini {
                (
                    file.extension()
                        .is_some_and(|extension| extension == "jsonl"),
                    0,
                )
            } else if matches!(format, Format::Codex | Format::Claude) {
                (
                    file.extension()
                        .is_some_and(|extension| extension == "jsonl"),
                    epoch.length,
                )
            } else {
                (false, epoch.length)
            };
            if index.get(&id).is_none_or(|(_, old)| rank > *old) {
                index.insert(id, (file, rank));
            }
        }
    }
    Ok(index
        .into_iter()
        .map(|(id, (path, _))| (id, path))
        .collect())
}

fn main_file(
    format: Format,
    id: &str,
    roots: &[String],
    control: &TranscriptControl<'_>,
) -> Result<PathBuf, ReaderError> {
    if format == Format::Antigravity {
        let mut compact_fallback: Option<PathBuf> = None;
        for root in roots {
            control.check()?;
            let root_path = Path::new(root);
            for base in [root_path.join(id), root_path.join("brain").join(id)] {
                let logs = base.join(".system_generated").join("logs");
                let full_candidate = logs.join("transcript_full.jsonl");
                if crate::fs_safe::check_ancestors_no_reparse(&full_candidate).is_ok()
                    && transcript_lines::epoch(&full_candidate).is_ok()
                {
                    return Ok(full_candidate);
                }
                if compact_fallback.is_none() {
                    let compact_candidate = logs.join("transcript.jsonl");
                    if crate::fs_safe::check_ancestors_no_reparse(&compact_candidate).is_ok()
                        && transcript_lines::epoch(&compact_candidate).is_ok()
                    {
                        compact_fallback = Some(compact_candidate);
                    }
                }
            }
        }
        if let Some(found) = compact_fallback {
            return Ok(found);
        }
    }
    let collect_paths = |force_refresh: bool| -> Result<Vec<PathBuf>, ReaderError> {
        let mut paths = Vec::new();
        for root in roots {
            control.check()?;
            if format == Format::Antigravity {
                let descend = |directory: &str, name: &str| {
                    let path = Path::new(directory);
                    let brain = |path: &Path| {
                        path.file_name().and_then(|name| name.to_str()) == Some("brain")
                    };
                    if brain(path) {
                        return name == id;
                    }
                    if path.parent().is_some_and(brain) {
                        return name == ".system_generated";
                    }
                    if path
                        .file_name()
                        .and_then(|name| name.to_str())
                        == Some(".system_generated")
                        && path.parent().and_then(Path::parent).is_some_and(brain)
                    {
                        return name == "logs";
                    }
                    true
                };
                if let Ok(listed) =
                    policy::files_under("antigravity", root, &mut Audit::new(), Some(&descend))
                {
                    paths.extend(listed.files.into_iter().map(PathBuf::from));
                }
            } else {
                paths.extend(cached_format_list(format, root, force_refresh));
            }
        }
        Ok(paths)
    };

    let pick_best = |matching: &[&PathBuf]| -> Option<PathBuf> {
        let mut best = None;
        for file in matching {
            if let Ok(epoch) = transcript_lines::epoch(file) {
                let modified = matches!(format, Format::Codex | Format::Claude | Format::Gemini)
                    .then_some(epoch.modified);
                let size_rank = if format == Format::DeepSeek {
                    version(file)
                } else {
                    epoch.length
                };
                let preferred = match format {
                    Format::Gemini | Format::Codex | Format::Claude => file
                        .extension()
                        .is_some_and(|extension| extension == "jsonl"),
                    Format::Antigravity => full_antigravity(file),
                    Format::Kimi => file
                        .parent()
                        .and_then(Path::file_name)
                        .is_some_and(|name| name == "main"),
                    _ => false,
                };
                let size_rank = if format == Format::Antigravity {
                    0
                } else {
                    size_rank
                };
                let key = (preferred, size_rank, modified);
                if best.as_ref().is_none_or(|(_, previous)| key > *previous) {
                    best = Some(((*file).to_owned(), key));
                }
            }
        }
        best.map(|(path, _)| path)
    };

    // Fast path 1: try `by_name` on cached directory listing (0 walks on hit).
    let mut paths = collect_paths(false)?;
    let cached_name_hits: Vec<&PathBuf> = paths.iter().filter(|f| by_name(f, format, id)).collect();
    if let Some(found) = pick_best(&cached_name_hits) {
        return Ok(found);
    }

    // Fast path 2: on `by_name` miss for cached formats, refresh the directory list BEFORE
    // ever entering the expensive `MAX_HEADERS` content scan so brand-new nested session files
    // resolve immediately without scanning thousands of stale files.
    if format != Format::Antigravity && format != Format::DeepSeek {
        paths = collect_paths(true)?;
        let fresh_name_hits: Vec<&PathBuf> =
            paths.iter().filter(|f| by_name(f, format, id)).collect();
        if let Some(found) = pick_best(&fresh_name_hits) {
            return Ok(found);
        }
    }

    // Slow fallback: header inspection on the fresh listing only when filename does not carry `id`.
    let mut header_hits: Vec<&PathBuf> = Vec::new();
    if matches!(
        format,
        Format::Codex
            | Format::Claude
            | Format::Qoder
            | Format::Droid
            | Format::Mistral
            | Format::CommandCode
            | Format::Amp
            | Format::Muse
            | Format::WorkBuddy
            | Format::Gemini
            | Format::Pi
            | Format::Qwen
            | Format::DeepSeek
    ) {
        for path in paths
            .iter()
            .filter(|file| {
                file.parent()
                    .and_then(Path::file_name)
                    .is_none_or(|name| name != "subagents")
            })
            .take(if format == Format::DeepSeek {
                500
            } else {
                MAX_HEADERS
            })
        {
            control.check()?;
            if header_matches(path, format, id) {
                header_hits.push(path);
            }
        }
    }
    pick_best(&header_hits).ok_or(ReaderError::NotFound)
}

fn version(file: &Path) -> u64 {
    file.to_str()
        .and_then(crate::extended_sources::generation)
        .unwrap_or_default()
        .max(0) as u64
}

fn full_antigravity(file: &Path) -> bool {
    file.file_name()
        .is_some_and(|name| name == "transcript_full.jsonl")
}

fn agent_file(file: &Path) -> bool {
    jsonl_file_name(file)
        && path_name(file)
            .strip_prefix("agent-")
            .is_some_and(|name| !name.is_empty())
}



fn sort_subagents(files: &mut Vec<PathBuf>) {
    files.sort_by(|left, right| {
        left.to_string_lossy()
            .encode_utf16()
            .cmp(right.to_string_lossy().encode_utf16())
    });
    files.truncate(MAX_SUBAGENTS);
}

fn subagents(
    main: &Path,
    id: &str,
    format: Format,
    control: &TranscriptControl<'_>,
) -> Result<Vec<PathBuf>, ReaderError> {
    let Some(parent) = main.parent() else {
        return Ok(Vec::new());
    };
    let mut files = placed_subagents(parent, &[path_name(main), "subagents"], format.name());
    files.retain(|file| agent_file(file));
    if !agent_file(main) {
        let current_mtime = dir_mtime_ms(parent);
        let cache_key = (format, parent.to_path_buf());
        let cached_matches = if current_mtime.is_some() {
            SUBAGENT_DIR_CACHE.lock().ok().and_then(|guard| {
                guard
                    .get(&cache_key)
                    .filter(|entry| {
                        entry.dir_mtime == current_mtime
                            && entry.listed_at.elapsed().as_secs() < ROOT_LIST_TTL_SECS
                    })
                    .map(|entry| entry.by_session.get(id).cloned().unwrap_or_default())
            })
        } else {
            None
        };
        if let Some(hits) = cached_matches {
            files.extend(hits);
        } else if let Ok(entries) = fs::read_dir(parent) {
            let mut siblings: Vec<_> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|file| agent_file(file))
                .collect();
            siblings.sort();
            let mut by_session: HashMap<String, Vec<PathBuf>> = HashMap::new();
            for sibling in siblings.into_iter().take(MAX_HEADERS) {
                control.check()?;
                for sid in extract_sibling_session_ids(&sibling) {
                    by_session.entry(sid).or_default().push(sibling.clone());
                }
            }
            if let Some(hits) = by_session.get(id) {
                files.extend(hits.iter().cloned());
            }
            if current_mtime.is_some() {
                if let Ok(mut guard) = SUBAGENT_DIR_CACHE.lock() {
                    if guard.len() >= MAX_SUBAGENT_DIR_CACHE {
                        guard.clear();
                    }
                    guard.insert(
                        cache_key,
                        SubagentDirCache {
                            listed_at: std::time::Instant::now(),
                            dir_mtime: current_mtime,
                            by_session,
                        },
                    );
                }
            }
        }
    }
    sort_subagents(&mut files);
    Ok(files)
}

pub struct Sources {
    pub format: Format,
    pub sources: Vec<Source>,
    pub dependencies: Vec<(PathBuf, Option<SourceEpoch>)>,
}

impl Sources {
    pub fn resolve_file_with_stamp(
        format: Format,
        id: &str,
        roots: &[String],
        expected_stamp: Option<&str>,
        control: &TranscriptControl<'_>,
    ) -> Result<Self, ReaderError> {
        if let Some(hint) = lookup_path_hint(format, id, roots) {
            if transcript_lines::epoch(&hint.path).is_ok() {
                if let Some(stamp) = expected_stamp {
                    if let Ok(sources) = Self::from_listed(format, hint.path.clone(), id, true, control) {
                        if sources.stamp() == stamp {
                            return Ok(sources);
                        }
                    }
                } else {
                    let dirs_unchanged = !hint.dir_epochs.is_empty()
                        && hint
                            .dir_epochs
                            .iter()
                            .all(|(dir, prev)| prev.is_some() && dir_mtime_ms(dir) == *prev);
                    if dirs_unchanged && (by_name(&hint.path, format, id) || header_matches(&hint.path, format, id)) {
                        if let Ok(sources) = Self::from_listed(format, hint.path, id, true, control) {
                            return Ok(sources);
                        }
                    }
                }
            }
        }
        let main = main_file(format, id, roots, control)?;
        record_path_hint(format, id, roots, &main);
        Self::from_listed(format, main, id, true, control)
    }

    pub fn from_listed(
        format: Format,
        main: PathBuf,
        id: &str,
        direct: bool,
        control: &TranscriptControl<'_>,
    ) -> Result<Self, ReaderError> {
        let children = match format {
            Format::Claude | Format::Qoder => subagents(&main, id, format, control)?,
            Format::Cursor if direct => {
                let mut files = main
                    .parent()
                    .map(|parent| placed_subagents(parent, &["subagents"], "transcript:cursor-sub"))
                    .unwrap_or_default();
                sort_subagents(&mut files);
                files
            }
            _ => Vec::new(),
        };
        let decode = match format {
            Format::Codex => Decode::Codex { events: false },
            Format::Claude => Decode::Claude {
                embedded: direct && children.is_empty(),
            },
            Format::Qoder => Decode::Qoder {
                embedded: direct && children.is_empty(),
            },
            Format::Copilot => Decode::Copilot,
            Format::WorkBuddy => Decode::WorkBuddy,
            Format::Cursor => Decode::Cursor,
            Format::Cline | Format::Kilo => Decode::Cline(format),
            Format::Continue => Decode::Continue,
            Format::Gemini => Decode::Gemini,
            Format::Pi => Decode::Pi,
            Format::Qwen => Decode::Qwen,
            Format::DeepSeek => Decode::DeepSeek,
            Format::Kimi => Decode::Kimi,
            Format::Antigravity => Decode::Antigravity,
            Format::Droid
            | Format::Mistral
            | Format::Grok
            | Format::CommandCode
            | Format::Amp
            | Format::Muse => Decode::Batch2(format),
            _ => return Err(ReaderError::Unsupported),
        };
        let epoch = transcript_lines::epoch(&main).map_err(ReaderError::from)?;
        let rows = if format == Format::Amp
            && main.extension().is_some_and(|ext| ext == "json")
        {
            let bytes = policy::read_bytes(&main.to_string_lossy(), &mut Audit::new())
                .map_err(|_| ReaderError::Unreadable)?;
            let doc: Value =
                serde_json::from_slice(&bytes).map_err(|_| ReaderError::Unreadable)?;
            doc.get("messages").and_then(Value::as_array).cloned()
        } else {
            None
        };
        let mut sources = vec![Source {
            path: main,
            epoch: Some(epoch),
            decode,
            side: None,
            rows,
            plan: None,
        }];
        sources.extend(children.into_iter().map(|path| {
            let epoch = transcript_lines::epoch(&path).ok();
            let (decode, side) = if matches!(format, Format::Cursor) {
                (Decode::Cursor, prefix(path_name(&path), 12))
            } else if matches!(format, Format::Qoder) {
                (
                    Decode::Qoder { embedded: false },
                    path_name(&path)
                        .strip_prefix("agent-")
                        .filter(|id| !id.is_empty())
                        .unwrap_or("agent"),
                )
            } else {
                (
                    Decode::Claude { embedded: false },
                    path_name(&path)
                        .strip_prefix("agent-")
                        .filter(|id| !id.is_empty())
                        .unwrap_or("agent"),
                )
            };
            let side = side.to_owned();
            Source {
                path,
                epoch,
                decode,
                side: Some(side),
                rows: None,
                plan: None,
            }
        }));
        Ok(Self {
            format,
            sources,
            dependencies: Vec::new(),
        })
    }

    pub fn stamp(&self) -> String {
        if self.dependencies.is_empty() {
            return stamp_of(self.sources.iter().map(|source| source.epoch));
        }
        stamp_of(self.dependencies.iter().map(|(_, epoch)| *epoch))
    }

    pub fn verify(&self) -> Result<(), ReaderError> {
        if self.sources.iter().all(Source::exists_unchanged)
            && self
                .dependencies
                .iter()
                .all(|(file, saved)| transcript_lines::epoch(file).ok() == *saved)
        {
            Ok(())
        } else {
            Err(ReaderError::Changed)
        }
    }
}

pub(super) fn stamp_now_file(
    format: Format,
    id: &str,
    roots: &[String],
    control: &TranscriptControl<'_>,
) -> Result<String, ReaderError> {
    if let Some(hint) = lookup_path_hint(format, id, roots) {
        let dirs_unchanged = !hint.dir_epochs.is_empty()
            && hint
                .dir_epochs
                .iter()
                .all(|(dir, prev)| prev.is_some() && dir_mtime_ms(dir) == *prev);
        if dirs_unchanged
            && transcript_lines::epoch(&hint.path).is_ok()
            && (by_name(&hint.path, format, id) || header_matches(&hint.path, format, id))
        {
            if hint
                .path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                return Ok(stamp_of([transcript_lines::epoch(&hint.path).ok()]));
            }
            if let Ok(sources) = Sources::from_listed(format, hint.path, id, true, control) {
                return Ok(sources.stamp());
            }
        }
    }
    let file = main_file(format, id, roots, control)?;
    record_path_hint(format, id, roots, &file);
    if file
        .extension()
        .is_some_and(|extension| extension == "json")
    {
        return Ok(stamp_of([transcript_lines::epoch(&file).ok()]));
    }
    Ok(Sources::from_listed(format, file, id, true, control)?.stamp())
}

pub fn prepare_codex(
    source: &mut Source,
    reader: &mut JsonlReader,
    control: &TranscriptControl<'_>,
) -> Result<(), ReaderError> {
    let mut messages = false;
    reader.visit_raw(|_, raw| {
        if control.check().is_err() {
            return ControlFlow::Break(());
        }
        // Fast byte prefilter: skip JSON parsing on lines that cannot be a `response_item` message.
        if memchr::memmem::find(raw, b"\"response_item\"").is_none() {
            return ControlFlow::Continue(());
        }
        let row = serde_json::from_slice::<Value>(raw).ok();
        if row.as_ref().is_some_and(transcript_events::codex_message) {
            messages = true;
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })?;
    control.check()?;
    source.decode = Decode::Codex { events: !messages };
    reader.rewind()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    static TEST_CACHE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    #[test]
    fn brand_new_nested_file_within_cache_ttl_resolves_via_fresh_by_name() {
        let _guard = TEST_CACHE_LOCK.lock().expect("lock");
        clear_source_caches();
        let dir = tempdir().expect("tempdir");
        let root = dir.path().join("sessions");
        let nested = root.join("2026").join("12").join("30");
        fs::create_dir_all(&nested).expect("mkdir");

        let old_id = "019c1111-1111-7111-8111-111111111111";
        let new_id = "019c2222-2222-7222-8222-222222222222";
        let old_file = nested.join(format!("rollout-2026-12-30T10-00-00-{old_id}.jsonl"));
        fs::write(
            &old_file,
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{old_id}\"}}}}\n"),
        )
        .expect("write old");

        let root_str = root.to_string_lossy().to_string();
        let roots = vec![root_str.clone()];
        let control = TranscriptControl::default();

        // Populate ROOT_LIST_CACHE on the first resolution.
        let resolved_old =
            Sources::resolve_file_with_stamp(Format::Codex, old_id, &roots, None, &control)
                .expect("resolve old");
        assert_eq!(resolved_old.sources[0].path, old_file);
        {
            let cache = ROOT_LIST_CACHE.lock().expect("root cache");
            let entry = cache
                .get(&(Format::Codex, root_str.clone()))
                .expect("root cache populated");
            assert_eq!(entry.files.len(), 1);
        }

        // Create a brand-new file inside the already-existing nested subdir within the 30s TTL
        // (top-level root mtime does not change). Resolution must refresh `by_name` immediately
        // instead of failing or scanning stale headers.
        let new_file = nested.join(format!("rollout-2026-12-30T10-05-00-{new_id}.jsonl"));
        fs::write(
            &new_file,
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{new_id}\"}}}}\n"),
        )
        .expect("write new");

        let resolved_new =
            Sources::resolve_file_with_stamp(Format::Codex, new_id, &roots, None, &control)
                .expect("resolve new nested file within TTL");
        assert_eq!(resolved_new.sources[0].path, new_file);
        {
            let cache = ROOT_LIST_CACHE.lock().expect("root cache refreshed");
            let entry = cache
                .get(&(Format::Codex, root_str))
                .expect("root cache entry present");
            assert!(entry.files.contains(&new_file));
        }

        clear_source_caches();
        assert!(ROOT_LIST_CACHE.lock().expect("root cache cleared").is_empty());
    }

    #[test]
    fn claude_sibling_subagents_cached_in_subagent_dir_cache() {
        let _guard = TEST_CACHE_LOCK.lock().expect("lock");
        clear_source_caches();
        let dir = tempdir().expect("tempdir");
        let proj = dir.path().join("project-a");
        fs::create_dir_all(&proj).expect("mkdir");

        let main_id = "claude-main-session-01";
        let main_file = proj.join(format!("{main_id}.jsonl"));
        fs::write(
            &main_file,
            format!("{{\"type\":\"user\",\"sessionId\":\"{main_id}\",\"message\":{{\"content\":\"hi\"}}}}\n"),
        )
        .expect("write main");

        let mut expected_hits = Vec::new();
        for idx in 0..210usize {
            let sid = if idx % 70 == 0 {
                main_id.to_owned()
            } else {
                format!("other-session-{idx}")
            };
            let sibling = proj.join(format!("agent-sub-{idx:03}.jsonl"));
            fs::write(
                &sibling,
                format!("{{\"type\":\"assistant\",\"sessionId\":\"{sid}\",\"message\":{{\"content\":\"ok\"}}}}\n"),
            )
            .expect("write sibling");
            if sid == main_id {
                expected_hits.push(sibling);
            }
        }
        assert_eq!(expected_hits.len(), 3);

        let control = TranscriptControl::default();
        let first = subagents(&main_file, main_id, Format::Claude, &control).expect("first subagents");
        assert_eq!(first, expected_hits);

        {
            let cache = SUBAGENT_DIR_CACHE.lock().expect("subagent cache");
            let entry = cache
                .get(&(Format::Claude, proj.clone()))
                .expect("subagent dir cached");
            assert_eq!(
                entry.by_session.get(main_id).map(Vec::len),
                Some(3)
            );
        }

        // Second call must hit SUBAGENT_DIR_CACHE with identical result.
        let second =
            subagents(&main_file, main_id, Format::Claude, &control).expect("second subagents");
        assert_eq!(second, expected_hits);

        clear_source_caches();
        assert!(SUBAGENT_DIR_CACHE
            .lock()
            .expect("subagent cache cleared")
            .is_empty());
    }
}
