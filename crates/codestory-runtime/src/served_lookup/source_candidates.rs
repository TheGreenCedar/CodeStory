//! Bounded text evidence for focused questions when a callable cannot be verified.

use super::*;

const ENTRY_LIMIT: usize = 4_096;
const FILE_LIMIT: usize = 384;
const SCAN_BYTES: usize = 12 * 1024 * 1024;
type TermMask = u128;
const TERM_LIMIT: usize = TermMask::BITS as usize;
const NAME_LIMIT: usize = 20;
const PARSE_LIMIT: usize = 8;
const HELPER_LIMIT: usize = 12;
const WINDOWS_PER_FILE: usize = 4;
const RADIUS: usize = 2;

#[derive(Clone, Copy)]
struct Window {
    named: bool,
    line: usize,
    first: usize,
    end: usize,
    exact: TermMask,
    nearby: TermMask,
}

struct CandidateFile {
    path: PathBuf,
    text: String,
    path_terms: TermMask,
    file_terms: TermMask,
    windows: Vec<Window>,
}

pub(super) struct LiveCandidates {
    pub text: String,
    pub named: bool,
}

pub(super) enum Focus<'a> {
    Question,
    Changed(&'a [(&'a str, &'a str)]),
    /// A declaration has already been shown. Look for the remaining
    /// names and possible helpers, without starting a second prose search.
    Related(HashSet<String>),
}

struct Scan {
    files: Vec<CandidateFile>,
    direct: usize,
    skipped: usize,
    limited: bool,
}

/// A stale file can suggest where to look, never which lines to show.
/// Search for moved declarations and possible helpers in the same byte
/// budget as a normal unindexed lookup.
pub(super) fn live_candidates(
    root: &Path,
    question: &str,
    file_globs: &[String],
    limit: usize,
    body_lines: Option<usize>,
    max_bytes: usize,
    focus: Focus<'_>,
) -> Result<LiveCandidates, ApiError> {
    let (changed, related) = match focus {
        Focus::Question => (&[][..], None),
        Focus::Changed(files) => (files, None),
        Focus::Related(helpers) => (&[][..], Some(helpers)),
    };
    let terms = question_terms(question);
    let mut out = String::from("Live text candidates. Call relationships unavailable here.\n");
    // A quoted identifier or an old declaration name can be meaningful
    // even if it is also a common word we drop from prose.
    let names: HashSet<_> = crate::callable_search::literal_names(question)
        .chain(changed.iter().map(|&(_, name)| name))
        .filter(|s| s.len() >= 2)
        .take(NAME_LIMIT)
        .collect();
    if terms.is_empty() && names.is_empty() {
        out.push_str("No searchable terms in the question. Try an exact name or path.\n");
        return Ok(LiveCandidates {
            text: bound_reply(out, max_bytes, &[]),
            named: false,
        });
    }
    let canonical_root = root.canonicalize().map_err(|err| {
        ApiError::invalid_argument(format!("Could not resolve the project: {err}"))
    })?;
    // The words inside a single identifier aren't independent path clues.
    // "get" in getRows shouldn't promote every getter ahead of the source.
    let path_terms = (!names.contains(question.trim())).then_some(&terms);
    let Scan {
        mut files,
        direct,
        skipped,
        limited,
    } = scan_sources(root, &canonical_root, file_globs, changed, path_terms)?;
    let read = files.len();
    let ranked = rank_windows(root, &mut files, direct, &names, &terms, related);
    let mut storage = Vec::new();
    let mut excerpts = String::new();
    let mut follow_up = None;
    let mut source_lines = body_lines.unwrap_or(0);
    let mut shown = 0;
    let mut drifted = 0;
    let mut named = false;
    // Revalidate only a bounded shortlist before displaying any excerpt.
    for (file, window) in ranked.iter().take(limit.saturating_mul(2).min(40)) {
        if shown == limit {
            break;
        }
        if !file
            .path
            .strip_prefix(root)
            .is_ok_and(|p| discoverable_path(root, &file.path, p))
        {
            drifted += 1;
            continue;
        }
        let Some(text) = load_live(
            &canonical_root,
            &file.path,
            SOURCE_SCAN_FILE_BYTES,
            &mut storage,
        )
        .filter(|text| *text == file.text) else {
            drifted += 1;
            continue;
        };
        let lines = text.lines().collect::<Vec<_>>();
        let (first, end) = (window.first, window.end);
        if first >= end || end > lines.len() {
            continue;
        }
        let path = printable(&project_path(root, &file.path));
        named |= window.named;
        shown += 1;
        let _ = writeln!(out, "{shown}. {path}:{}-{end}", first + 1);
        follow_up.get_or_insert_with(|| format!("follow-up: read {path}:{}-{end}\n", first + 1));
        let count = (end - first).min(source_lines);
        if count > 0 {
            let start = first
                .max(window.line.saturating_sub(count / 2))
                .min(end - count);
            let _ = writeln!(excerpts, "== {path}:{}", start + 1);
            for (offset, line) in lines[start..start + count].iter().enumerate() {
                let _ = writeln!(excerpts, "{}: {}", start + offset + 1, bounded(line));
            }
            source_lines -= count;
        }
    }
    if shown == 0 {
        out.push_str(
            "No verified live text matches in the scanned files. Try an exact name or path.\n",
        );
    }
    if limited || skipped != 0 || drifted != 0 || ranked.len() > shown {
        let _ = writeln!(
            out,
            "Coverage: {read} files read, {skipped} skipped, {drifted} changed, {} matches omitted. Scan limit reached: {limited}.",
            ranked.len() - shown,
        );
    }
    out.push_str(&excerpts);
    Ok(LiveCandidates {
        text: bound_reply(out, max_bytes, &[follow_up.as_deref()]),
        named,
    })
}

fn scan_sources(
    root: &Path,
    canonical_root: &Path,
    file_globs: &[String],
    changed: &[(&str, &str)],
    path_terms: Option<&HashMap<String, TermMask>>,
) -> Result<Scan, ApiError> {
    // Count visited directories as well as files so a sparse glob also has
    // a work limit. Match the ordinary live walk's ignore configuration.
    let walk = walk_live_source(root);
    let scope = lookup_scope(root, file_globs)?;
    let mut files = Vec::<CandidateFile>::new();
    let mut storage = Vec::new();
    let mut examined = 0;
    let mut bytes = 0;
    let mut skipped = 0;
    let mut limited = false;
    // Try the previous location first even beyond the normal walk limit.
    // Admit it under exactly the same project, ignore, size and glob rules.
    let mut preferred = HashSet::new();
    for &(path, _) in changed {
        if preferred.len() == PARSE_LIMIT || !preferred.insert(path) {
            continue;
        }
        examined += 1;
        if let Some((relative, text)) =
            super::explicit_source::read_path(root, scope.as_ref(), path, SOURCE_SCAN_FILE_BYTES)
        {
            bytes += text.len();
            files.push(CandidateFile::new(root.join(relative), text));
        } else {
            skipped += 1;
        }
    }
    let direct = files.len();
    let mut paths = Vec::new();
    for (number, entry) in walk.build().enumerate() {
        if number == ENTRY_LIMIT || (path_terms.is_none() && paths.len() + examined == FILE_LIMIT) {
            limited = true;
            break;
        }
        let Ok(entry) = entry else {
            skipped += 1;
            continue;
        };
        // Globs can narrow an implicit read, never re-include ignored source.
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !entry
                .path()
                .strip_prefix(root)
                .is_ok_and(|path| in_scope(scope.as_ref(), path))
        {
            continue;
        }
        let path = entry.into_path();
        if files[..direct].iter().any(|f| f.path == path) {
            continue;
        }
        paths.push(path);
    }
    // Allocate the same read budget after seeing path clues, so the
    // checkout's directory order doesn't decide what an agent can find.
    if let Some(terms) = path_terms {
        paths.sort_by_cached_key(|path| {
            let relative = path.strip_prefix(root).unwrap_or(path);
            (
                Reverse(tokens(&relative.to_string_lossy(), terms).count_ones()),
                !implementation_file(relative),
            )
        });
    }
    for path in paths {
        if examined == FILE_LIMIT || bytes == SCAN_BYTES {
            limited = true;
            break;
        }
        examined += 1;
        let loaded = load_live(
            canonical_root,
            &path,
            (SCAN_BYTES - bytes).min(SOURCE_SCAN_FILE_BYTES),
            &mut storage,
        );
        let Some(text) = loaded else {
            bytes += storage.len();
            skipped += 1;
            continue;
        };
        bytes += text.len();
        files.push(CandidateFile::new(path, text.to_owned()));
    }
    Ok(Scan {
        files,
        direct,
        skipped,
        limited,
    })
}

fn rank_windows<'a>(
    root: &Path,
    files: &'a mut [CandidateFile],
    direct: usize,
    names: &HashSet<&str>,
    terms: &HashMap<String, TermMask>,
    related: Option<HashSet<String>>,
) -> Vec<(&'a CandidateFile, &'a Window)> {
    let mut frequency = [0usize; TERM_LIMIT];
    // One bounded set of bytes supplies both the requested definition and
    // the helpers it now mentions, independent of directory traversal order.
    let mut focused = related.is_some();
    let mut helpers = related.unwrap_or_default();
    if !names.is_empty() {
        let mut candidates = files
            .iter_mut()
            .enumerate()
            .filter(|(i, file)| *i < direct || names.iter().any(|name| file.text.contains(name)));
        let mut definitions = 0;
        for (_, file) in candidates.by_ref().take(PARSE_LIMIT) {
            file.parse_definitions(root, names, &mut helpers);
            definitions += file.windows.len();
        }
        // A proposed name in a comment isn't a second definition. If
        // we couldn't check all candidates, keep the other clues too.
        focused |= (names.len() == 1 && definitions > 0)
            || (definitions == 1 && candidates.next().is_none());
    }
    for file in files.iter_mut() {
        let lines = file.text.lines().collect::<Vec<_>>();
        if focused {
            let test = is_test(file.path.strip_prefix(root).unwrap_or(&file.path));
            let related = related_windows(&lines, &helpers, names, test, &file.windows);
            file.windows.extend(related);
        } else {
            let masks = lines
                .iter()
                .map(|line| tokens(line, terms))
                .collect::<Vec<_>>();
            let present = masks.iter().fold(0, |all, mask| all | mask);
            for (offset, count) in frequency.iter_mut().enumerate() {
                *count += usize::from(present & (1 << offset) != 0);
            }
            file.file_terms = present;
            file.path_terms = tokens(&project_path(root, &file.path), terms);
            file.windows = ranked_windows(&masks, &lines, names);
        }
    }
    // Count distinct files, not occurrences. Repetition in a fixture
    // shouldn't make it outweigh several independent clues in a source file.
    let weights = frequency.map(|count| ((files.len() + 1) / (count + 1)).ilog2() + 1);
    let score = |mut mask: TermMask| {
        let mut sum = 0;
        while mask != 0 {
            sum += weights[mask.trailing_zeros() as usize];
            mask &= mask - 1;
        }
        sum
    };
    let mut ranked = files
        .iter()
        .flat_map(|file| file.windows.iter().map(move |window| (file, window)))
        .collect::<Vec<_>>();
    ranked.sort_by_cached_key(|&(file, window)| {
        let relative = file.path.strip_prefix(root).unwrap_or(&file.path);
        let mut priority = score(file.file_terms)
            + 2 * score(file.path_terms)
            + score(window.nearby)
            + score(window.exact);
        if !focused && !implementation_file(relative) {
            priority /= 2;
        }
        (
            Reverse(window.named.then_some(window.exact.count_ones())),
            !window.named && !focused && names.len() != 1 && window.line != file.windows[0].line,
            Reverse(priority),
            Reverse(window.nearby.count_ones()),
            &file.path,
            window.line,
        )
    });

    ranked
}

fn implementation_file(path: &Path) -> bool {
    use codestory_store::FileRole;
    codestory_workspace::has_supported_source_route(path)
        && matches!(
            FileRole::classify_path(path),
            FileRole::Source | FileRole::Entrypoint
        )
}

pub(super) fn is_test(path: &Path) -> bool {
    codestory_store::FileRole::classify_path(path) == codestory_store::FileRole::Test
}

pub(super) fn matches_name(path: &Path, name: &str, words: &HashSet<&str>) -> bool {
    words.contains(name)
        || (words.iter().any(|term| {
            term.contains('_') && name.strip_suffix(term).is_some_and(|s| s.ends_with('_'))
        }) && !is_test(path))
}

impl CandidateFile {
    fn new(path: PathBuf, text: String) -> Self {
        Self {
            path,
            text,
            windows: Vec::new(),
            path_terms: 0,
            file_terms: 0,
        }
    }

    fn parse_definitions(
        &mut self,
        root: &Path,
        names: &HashSet<&str>,
        helpers: &mut HashSet<String>,
    ) {
        let Some(spans) = codestory_indexer::named_callable_spans(&self.path, &self.text) else {
            return;
        };
        let relative = self.path.strip_prefix(root).unwrap_or(&self.path);
        for (name, span) in spans {
            let name = name.rsplit("::").next().unwrap_or(name);
            if !matches_name(relative, name, names) {
                continue;
            }
            let first = span.start_line as usize - 1;
            let end = span.end_line as usize;
            self.windows.push(Window {
                named: true,
                line: first,
                first,
                end,
                exact: 0,
                nearby: 0,
            });
            let body = self
                .text
                .lines()
                .take(end)
                .skip(span.body_start_line as usize - 1);
            add_helpers(helpers, name, body);
            if self.windows.len() == WINDOWS_PER_FILE {
                break;
            }
        }
    }
}

/// These are leads from the live text, never resolved calls.
pub(super) fn add_helpers<'a>(
    helpers: &mut HashSet<String>,
    name: &str,
    body: impl Iterator<Item = &'a str> + Clone,
) {
    // Local declarations are already visible. Their signatures also
    // contain parentheses, but are not calls to another implementation.
    let locals: HashSet<_> = body.clone().filter_map(declaration_name).collect();
    helpers.extend(
        body.flat_map(|line| line.split('(').rev().skip(1))
            .filter_map(|s| {
                s.trim_end()
                    .rsplit(|c: char| !is_declaration_char(c))
                    .next()
            })
            .filter(|n| n.len() >= 3 && *n != name && !locals.contains(n))
            .take(HELPER_LIMIT - helpers.len())
            .map(str::to_owned),
    );
}

// Once a definition is located, use the rest of the scan for likely
// helpers and tests. A generic prose match shouldn't take another slot.
fn related_windows(
    lines: &[&str],
    helpers: &HashSet<String>,
    names: &HashSet<&str>,
    test: bool,
    definitions: &[Window],
) -> Vec<Window> {
    let mut found: Vec<Window> = Vec::new();
    for (line, source) in lines.iter().enumerate() {
        if !source.contains('(') {
            continue;
        }
        let Some(name) = declaration_name(source) else {
            continue;
        };
        let helper = helpers.contains(name);
        let related_test = test && names.iter().any(|n| n.len() >= 3 && name.contains(n));
        if !helper && !related_test {
            continue;
        }
        let end = block_end(
            &lines[..(line + APPROXIMATE_LINE_CAP).min(lines.len())],
            line,
        ) + 1;
        let overlaps = |w: &Window| w.first < end && line < w.end;
        if definitions.iter().any(overlaps) {
            continue;
        }
        // Prefer the inner method when its class name also matched.
        found.retain(|w| !overlaps(w));
        found.push(Window {
            named: false,
            line,
            first: line,
            end,
            exact: TermMask::from(helper),
            nearby: 0,
        });
        if found.len() == WINDOWS_PER_FILE {
            break;
        }
    }
    if found.is_empty()
        && definitions.is_empty()
        && let Some(line) = lines.iter().position(|line| {
            (test || line.contains('(')) && names.iter().any(|n| word_offset(line, n).is_some())
        })
    {
        found.push(Window {
            named: false,
            line,
            first: line.saturating_sub(RADIUS),
            end: (line + RADIUS + 1).min(lines.len()),
            exact: 0,
            nearby: 0,
        });
    }
    found
}

pub(super) fn load_live<'a>(
    root: &Path,
    path: &Path,
    limit: usize,
    bytes: &'a mut Vec<u8>,
) -> Option<&'a str> {
    bytes.clear();
    let canonical = path.canonicalize().ok()?;
    if !canonical.starts_with(root) || !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(&canonical).ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > limit as u64 {
        return None;
    }
    (&file).take(limit as u64).read_to_end(bytes).ok()?;
    let after = file.metadata().ok()?;
    if bytes.len() as u64 != before.len()
        || before.len() != after.len()
        || before.modified().ok()? != after.modified().ok()?
        || path.canonicalize().ok()? != canonical
        || bytes.contains(&0)
    {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

fn ranked_windows(masks: &[TermMask], lines: &[&str], names: &HashSet<&str>) -> Vec<Window> {
    let mut best: Vec<Window> = Vec::new();
    let key = |window: &Window| {
        (
            window.named,
            window.nearby.count_ones(),
            window.exact.count_ones(),
            Reverse(window.line),
        )
    };
    for (line, (&exact, source)) in masks.iter().zip(lines).enumerate() {
        if exact == 0 {
            continue;
        }
        let radius = if names.len() == 1 { RADIUS } else { 2 * RADIUS };
        let mut first = line.saturating_sub(radius);
        let mut end = (line + radius + 1).min(lines.len());
        let nearby = masks[first..end].iter().fold(0, |all, mask| all | mask);
        let named = !names.is_empty()
            && source.contains('(')
            && declaration_name(source).is_some_and(|name| names.contains(name));
        if named {
            let bounded = &lines[..(line + APPROXIMATE_LINE_CAP).min(lines.len())];
            let last = block_end(bounded, line);
            if last > line {
                first = line;
                if line > 0 && lines[line - 1].trim_start().starts_with('@') {
                    first -= 1;
                }
                end = last + 1;
            }
        }
        let next = Window {
            named,
            line,
            first,
            end,
            exact,
            nearby,
        };
        // Compare the ranges actually displayed. A recursive call inside
        // the selected body must not use a second result slot.
        let overlaps = |old: &Window| old.first < end && first < old.end;
        if best
            .iter()
            .any(|old| overlaps(old) && key(old) >= key(&next))
        {
            continue;
        }
        best.retain(|old| !overlaps(old));
        best.push(next);
        best.sort_unstable_by_key(|window| Reverse(key(window)));
        best.truncate(WINDOWS_PER_FILE);
    }
    best
}

pub(super) fn question_terms(question: &str) -> HashMap<String, TermMask> {
    let mut terms = HashMap::new();
    visit_words(question, |word| {
        let term = normalized(word);
        if terms.len() < TERM_LIMIT
            && term.chars().count() >= 2
            && !matches!(
                term.as_str(),
                "a" | "an"
                    | "and"
                    | "are"
                    | "can"
                    | "do"
                    | "does"
                    | "for"
                    | "how"
                    | "in"
                    | "is"
                    | "it"
                    | "of"
                    | "on"
                    | "or"
                    | "set"
                    | "that"
                    | "the"
                    | "this"
                    | "to"
                    | "use"
                    | "what"
                    | "when"
                    | "where"
                    | "which"
                    | "with"
            )
        {
            let bit = 1 << terms.len();
            terms.entry(term).or_insert(bit);
        }
    });
    terms
}

fn normalized(word: &str) -> String {
    let mut lower = word.to_lowercase();
    if lower.len() >= 5 && lower.ends_with("ies") {
        lower.truncate(lower.len() - 3);
        lower.push('y');
    } else if lower.len() >= 5 && lower.ends_with('s') && !lower.ends_with("ss") {
        lower.pop();
    }
    lower
}

pub(super) fn tokens(text: &str, terms: &HashMap<String, TermMask>) -> TermMask {
    let mut matches = 0;
    visit_words(text, |word| {
        matches |= terms.get(&normalized(word)).copied().unwrap_or(0)
    });
    matches
}

fn visit_words(text: &str, mut visit: impl FnMut(&str)) {
    for word in text
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let mut chars = word.char_indices().peekable();
        let mut last: Option<char> = None;
        let mut start = 0;
        while let Some((offset, current)) = chars.next() {
            if current.is_uppercase()
                && last.is_some_and(|previous| {
                    previous.is_lowercase()
                        || (previous.is_uppercase()
                            && chars.peek().is_some_and(|(_, next)| next.is_lowercase()))
                })
            {
                visit(&word[start..offset]);
                start = offset;
            }
            last = Some(current);
        }
        visit(&word[start..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_live_declaration_beats_repeated_mentions_before_indexing() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("active_limit.md"), "active_limit() sets a cap.\n").unwrap();
        std::fs::write(
            root.join("policy.py"),
            "def active_limit(n):\n    if n < 0:\n        raise ValueError()\n    if n == 0:\n        return 42\n    return n\n",
        )
        .unwrap();
        let lookup = |lines| {
            live_candidates(
                root,
                "where is active_limit?",
                &[],
                1,
                lines,
                7_500,
                Focus::Question,
            )
            .unwrap()
            .text
        };
        let full = lookup(Some(10));
        assert!(full.contains("1. policy.py:1-6"), "{full}");
        assert!(full.contains("5:         return 42"), "{full}");
        let short = lookup(Some(1));
        assert!(short.contains("1: def active_limit(n):"), "{short}");
        assert!(!short.contains("raise ValueError"));
        assert!(!lookup(None).contains("def active_limit"));

        std::fs::write(root.join("example.py"), "def cap(): pass\n").unwrap();
        let prose = live_candidates(
            root,
            "what sets a cap?",
            &[],
            1,
            Some(10),
            7500,
            Focus::Question,
        )
        .unwrap()
        .text;
        assert!(prose.contains("active_limit.md"), "{prose}");
    }

    #[test]
    fn multiple_names_keep_the_words_that_distinguish_the_implementations() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("a.py"), "def read_item(): return local()\n").unwrap();
        std::fs::write(
            root.join("b.py"),
            "def load_item(): return remote(timeout)\n",
        )
        .unwrap();
        let reply = live_candidates(
            root,
            "Which of read_item and load_item sets the remote timeout?",
            &[],
            1,
            Some(10),
            7500,
            Focus::Question,
        )
        .unwrap();
        assert!(
            reply.text.contains("return remote(timeout)"),
            "{}",
            reply.text
        );
    }

    #[test]
    fn quoted_code_names_survive_the_prose_filter() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("state.py"), "def set(n):\n    return apply(n)\n").unwrap();
        let reply = live_candidates(
            root,
            "What does `set` do?",
            &[],
            1,
            Some(8),
            7500,
            Focus::Question,
        )
        .unwrap();
        assert!(reply.text.contains("return apply(n)"), "{}", reply.text);

        // Issue reports commonly quote values. They need not be functions.
        std::fs::write(root.join("routes.py"), "def path(x): return x\n").unwrap();
        std::fs::write(
            root.join("upload.py"),
            "def send(): return upload_remote_file(path, name)\n",
        )
        .unwrap();
        let report = live_candidates(
            root,
            "Remote file upload fails with `path` and `name`",
            &[],
            1,
            Some(8),
            7500,
            Focus::Question,
        )
        .unwrap();
        assert!(
            report.text.contains("upload_remote_file"),
            "{}",
            report.text
        );
    }

    #[test]
    fn live_candidates_use_the_ranges_they_show() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let lookup = |q, limit| {
            live_candidates(root, q, &[], limit, Some(60), 7500, Focus::Question)
                .unwrap()
                .text
        };
        std::fs::write(
            root.join("policy.py"),
            "def active_limit(n):\n    return 42\ndef allowed_items(n):\n    if n:\n        return 0\n    return allowed_items(n)\n",
        ).unwrap();
        let both = lookup("How do active_limit and allowed_items interact?", 2);
        assert!(
            both.contains("def active_limit") && both.contains("def allowed_items"),
            "{both}"
        );

        std::fs::write(root.join("test.py"), "assert allowed_items(1) == 0\n").unwrap();
        std::fs::write(
            root.join("policy.py"),
            "def allowed_items(n):\n    if n:\n        return 0\n    if n < 2:\n        return 1\n    return allowed_items(n)\n",
        ).unwrap();
        let recursive = lookup("allowed_items", 2);
        assert!(
            recursive.contains("test.py") && recursive.matches("6:     return").count() == 1,
            "{recursive}"
        );

        std::fs::write(root.join("guide.md"), "type parseToken to see options.").unwrap();
        std::fs::write(
            root.join("Parser.java"),
            "public Token parseToken(String input) {\n    return validate(input);\n}\n",
        )
        .unwrap();
        let prose = lookup("Where does parseToken validate input?", 1);
        assert!(prose.contains("Parser.java"), "{prose}");
    }

    #[test]
    fn a_long_report_can_identify_code_beyond_its_template() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(
            root.join("README.md"),
            "report problems with the latest release\n",
        )
        .unwrap();
        std::fs::write(
            root.join("storage.rs"),
            "fn write() { buffer.flush_journal(); }\n",
        )
        .unwrap();
        let report = "Please report problems with the latest release including operating system version, build type, dependencies, steps, current behavior, expected result, previous attempts, logs, environment, and additional context. Writing fails during buffer.flush_journal() in storage.rs";
        let reply = live_candidates(root, report, &[], 1, Some(10), 6000, Focus::Question).unwrap();
        assert!(
            reply.text.contains("buffer.flush_journal()"),
            "{}",
            reply.text
        );
    }

    #[test]
    fn rare_nearby_terms_locate_unindexed_config_with_scope_and_byte_limits() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir(root.join("settings")).unwrap();
        std::fs::write(root.join(".rgignore"), "ignored.env\n").unwrap();
        std::fs::write(root.join("ignored.env"), "CAFÉ_RETRY_DELAYS=true\n").unwrap();
        std::fs::write(
            root.join("settings/default.yml"),
            "retry_policy: standard\n",
        )
        .unwrap();
        std::fs::write(
            root.join("settings/region.toml"),
            "region = \"north\"\nCaféRetryDelay = 30\nlabel = \"Việt Nam\"\n",
        )
        .unwrap();
        let question = "Where are café retry delays set?";

        let reply = live_candidates(root, question, &[], 1, Some(10), 7_500, Focus::Question)
            .unwrap()
            .text;
        assert!(reply.contains("1. settings/region.toml:1-3"), "{reply}");
        assert!(reply.contains("2: CaféRetryDelay = 30"), "{reply}");
        assert!(reply.contains("3: label = \"Việt Nam\""), "{reply}");
        assert!(
            !reply.contains("ignored.env") && !reply.contains("default.yml"),
            "{reply}"
        );

        let scope = vec!["**/*.yml".into()];
        let compact = live_candidates(root, question, &scope, 1, None, 7_500, Focus::Question)
            .unwrap()
            .text;
        assert!(compact.contains("settings/default.yml:1-1"), "{compact}");
        assert!(!compact.contains("retry_policy") && !compact.contains("region.toml"));

        let ignored = live_candidates(
            root,
            question,
            &["ignored.env".into()],
            1,
            Some(10),
            7_500,
            Focus::Question,
        )
        .unwrap()
        .text;
        assert!(!ignored.contains("CAFÉ_RETRY_DELAYS"), "{ignored}");

        for cap in [1, 3, 45, 120, 250] {
            let reply = live_candidates(root, question, &[], 1, Some(10), cap, Focus::Question)
                .unwrap()
                .text;
            assert!(reply.len() <= cap, "budget {cap}: {reply}");
        }
    }
}
