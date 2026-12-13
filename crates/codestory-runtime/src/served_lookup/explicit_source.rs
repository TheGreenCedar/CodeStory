//! Exact coordinates in a question. Only current coordinates can seed
//! relationships, and only after the index verifies the observed bytes.

use super::*;
use codestory_indexer::qualified_callable::{CallableOwner, qualified_callable_ranges};
use std::ops::RangeInclusive;
use std::path::Component;

const MAX_LOCATIONS: usize = 2;
const MAX_HUNKS: usize = 4;
const MAX_SOURCE_LINES: u32 = 64;
const NAME_BYTES: usize = 24 * 1024 * 1024;
const NAME_ENTRIES: usize = 20_000;
const NAME_FILES: usize = 4_096;
const NAME_PARSE_FILES: usize = 24;

pub(super) struct ExplicitReply {
    pub text: String,
    pub locations: usize,
    pub bodies: RelationshipBodies,
    targets: Vec<Location>,
}

struct Location {
    path: String,
    text: String,
    lines: RangeInclusive<u32>,
    origin: Origin,
}

enum Origin {
    Path,
    Line,
    Diff,
    Declaration { spelling: String, limited: bool },
}

impl Origin {
    fn label(&self) -> &'static str {
        match self {
            Self::Path | Self::Line => "supplied path",
            Self::Diff => "diff before side",
            Self::Declaration { limited: false, .. } => "qualified declaration",
            Self::Declaration { limited: true, .. } => "qualified declaration, discovery limited",
        }
    }
}

impl ExplicitReply {
    // A qualified name already has a source range. Searching again for
    // just the member would add unrelated methods with the same name.
    pub(super) fn answered_names(&self, question: &str) -> Option<(BTreeSet<String>, String)> {
        let mut remaining = question.to_owned();
        let mut names = BTreeSet::new();
        for location in &self.targets {
            if let Origin::Declaration { spelling, .. } = &location.origin {
                let name = qualified_name(spelling)?;
                remaining = remaining.replace(spelling, " ");
                names.insert(format!("{}.{}", name.owner.name(), name.member));
            }
        }
        // Another source location needs its own lookup. An unquoted slash
        // in prose is not evidence of a path unless it resolved to a file.
        if names.is_empty()
            || self.locations != names.len()
            || cited_tokens(&remaining).iter().any(|(s, quoted)| {
                !s.trim().is_empty() && !identifier(s) && (*quoted || s.contains(['.', ':']))
            })
        {
            return None;
        }
        let additional = crate::callable_search::literal_names(&remaining)
            .collect::<Vec<_>>()
            .join(" ");
        Some((names, additional))
    }

    pub(super) fn helpers(&self) -> HashSet<String> {
        let mut helpers = HashSet::new();
        for location in &self.targets {
            if let Origin::Declaration { spelling, .. } = &location.origin {
                let body = location
                    .text
                    .lines()
                    .take(*location.lines.end() as usize)
                    .skip(*location.lines.start() as usize - 1);
                source_candidates::add_helpers(
                    &mut helpers,
                    crate::callable_search::short_name(spelling),
                    body,
                );
            }
        }
        helpers
    }

    /// Follow the selected declaration without walking the repository.
    pub(super) fn python_helpers(
        &mut self,
        root: &Path,
        scope: Option<&ignore::overrides::Override>,
        limit: usize,
    ) -> String {
        use codestory_indexer::qualified_callable::{PythonHelper, python_helpers};
        let [file] = &self.targets[..] else {
            return String::new();
        };
        if !file.path.ends_with(".py") || self.bodies.remaining == 0 {
            return String::new();
        }
        let mut out = String::new();
        let mut imports = Vec::new();
        let mut show = |path: &str, text: &str, range: &RangeInclusive<u32>| {
            let path = printable(path);
            if self.bodies.remaining > 0 && !self.bodies.printed.has_line(&path, *range.start()) {
                self.bodies.live_selection(
                    &mut out,
                    &path,
                    text,
                    Target::Range(*range.start(), *range.end()),
                );
            }
        };
        for helper in python_helpers(&file.text, &file.lines, limit) {
            match helper {
                PythonHelper::Local(span) => show(&file.path, &file.text, &span),
                PythonHelper::Import(name) => imports.push(name),
            }
        }
        let names = imports
            .iter()
            .filter_map(|spelling| {
                let (module, member) = spelling.rsplit_once('.')?;
                Some(QualifiedName {
                    spelling,
                    owner: CallableOwner::PythonModule(module),
                    module: Some(module),
                    member,
                })
            })
            .collect::<Vec<_>>();
        for helper in qualified_locations(root, scope, &names, Some(&file.path)) {
            show(&helper.path, &helper.text, &helper.lines);
        }
        if !out.is_empty() {
            out.insert_str(
                0,
                "Possible helpers from current source (bindings unverified):\n",
            );
        }
        out
    }

    /// Ranking on a supplied path mostly rediscovers the file. Keep any
    /// independent subject from the surrounding prose for the remaining slots.
    pub(super) fn additional_question(&self, question: &str) -> String {
        let mut prose = question.to_owned();
        for (token, _) in cited_tokens(question) {
            if let Some((path, Target::Line(line) | Target::Range(line, _))) = parse_selector(token)
                && self.targets.iter().any(|location| {
                    location.path == path.trim_start_matches("./") && location.lines.contains(&line)
                })
            {
                prose = prose.replace(token, " ");
            }
        }
        if !prose
            .split('`')
            .skip(1)
            .step_by(2)
            .any(|part| !part.trim().is_empty())
            && source_candidates::question_terms(&prose)
                .keys()
                .all(|term| {
                    matches!(
                        term.as_str(),
                        "its"
                            | "explain"
                            | "inspect"
                            | "show"
                            | "caller"
                            | "callee"
                            | "call"
                            | "reference"
                    )
                })
        {
            return String::new();
        }
        prose
    }

    pub(super) fn relationship_roots(
        &mut self,
        root: &Path,
        index: &mut Index<'_>,
        out: &mut String,
    ) -> Vec<NodeId> {
        let mut roots = Vec::new();
        for location in &self.targets {
            let file =
                LiveFile::from_bytes(root, root.join(&location.path), location.text.as_bytes());
            let target = Target::Line(*location.lines.start());
            if let Some(id) = relationship_definition(out, Some(index), &file, target, None) {
                if !roots.contains(&id) {
                    roots.push(id);
                }
            } else if matches!(location.origin, Origin::Line) && self.bodies.remaining > 0 {
                // Only a supplied line needs context. A one-line declaration
                // is complete and its neighbours can belong to other owners.
                self.bodies.live_selection(
                    out,
                    &location.path,
                    &location.text,
                    Target::Line(*location.lines.start()),
                );
            }
        }
        roots
    }
}

pub(super) fn render(
    root: &Path,
    scope: Option<&ignore::overrides::Override>,
    question: &str,
    max_locations: usize,
    body_lines: Option<usize>,
    max_bytes: usize,
) -> ExplicitReply {
    // Reserve room for ordinary results after excerpts, but never shorten
    // a single requested source line that fits in the reply.
    let limit_bytes = if max_bytes == 0 {
        DEFAULT_MAX_BYTES
    } else {
        max_bytes
    };
    let excerpt_cap = (limit_bytes / 3).clamp(128, 2_500).min(limit_bytes);
    let mut reply = ExplicitReply {
        text: String::new(),
        locations: 0,
        bodies: RelationshipBodies::new(body_lines, max_bytes),
        targets: Vec::new(),
    };
    let (prose, diffs) = split_question(question);
    let mut unique = BTreeSet::new();
    let cap_locations = max_locations.min(MAX_LOCATIONS);
    let mut locations = Vec::new();
    for diff in diffs.into_iter().take(MAX_HUNKS) {
        if let Some(hunks) = diff_locations(root, scope, &diff) {
            locations.extend(hunks);
        }
        if locations.len() >= cap_locations {
            break;
        }
    }
    let mut names = Vec::new();
    for (literal, quoted) in cited_tokens(&prose).into_iter().take(32) {
        if locations.len() >= cap_locations {
            break;
        }
        if !unique.insert((literal, quoted)) {
            continue;
        }
        if let Some(location) = explicit_path(root, scope, literal) {
            locations.push(location);
        } else if let Some(name) = qualified_name(literal)
            && (quoted
                || matches!(
                    name.owner,
                    CallableOwner::PythonClass(_) | CallableOwner::PythonModule(_)
                ))
        {
            names.push(name);
        }
    }
    if locations.len() < cap_locations && !names.is_empty() {
        locations.extend(qualified_locations(root, scope, &names, None));
    }
    let mut budget = reply.bodies.remaining;
    let mut emitted = BTreeSet::new();
    for location in locations {
        if reply.locations == cap_locations {
            break;
        }
        let (first, last) = (*location.lines.start(), *location.lines.end());
        if !emitted.insert((location.path.clone(), first, last)) {
            continue;
        }
        let path = printable(&location.path);
        let current = matches!(location.origin, Origin::Line | Origin::Declaration { .. });
        let cap = if current { limit_bytes } else { excerpt_cap };
        let prefix = if current { "== " } else { "" };
        let mut header = format!(
            "{prefix}{path}:{first}-{last} ({})\n",
            location.origin.label()
        );
        let row = (current && first == last && budget > 0).then(|| {
            let line = location
                .text
                .lines()
                .nth(first as usize - 1)
                .unwrap_or_default();
            format!("{first}: {}\n", printable(line))
        });
        let row_bytes = row.as_ref().map_or(0, String::len);
        if reply.text.len() + header.len() + row_bytes > cap && current {
            header = format!("{path}:{first}\n");
        }
        if reply.text.len() + header.len() > cap {
            break;
        }
        const INTRO: &str = "Explicit locations in current source:\n";
        if reply.locations == 0 && INTRO.len() + header.len() + row_bytes <= cap {
            reply.text.push_str(INTRO);
        }
        if row.is_some() || budget == 0 {
            reply.text.push_str(&header);
        }
        if budget > 0 {
            let before = budget;
            if let Some(row) = row {
                if reply.text.len() + row.len() <= cap {
                    reply.text.push_str(&row);
                    reply.bodies.printed.add(&path, first, first);
                    budget -= 1;
                } else if reply.text.len() < cap {
                    reply
                        .text
                        .push_str(&bound_reply(row, cap - reply.text.len(), &[]));
                }
            } else {
                let lines = location.text.lines().collect::<Vec<_>>();
                Page {
                    path: &path,
                    lines: &lines,
                    printed: &mut reply.bodies.printed,
                    max_bytes: cap,
                }
                .block(
                    &mut reply.text,
                    &mut budget,
                    first,
                    last,
                    "",
                    &format!(" ({})", location.origin.label()),
                );
            }
            reply.bodies.remaining -= before - budget;
        }
        if current {
            reply.targets.push(location);
        }
        reply.locations += 1;
    }
    reply.text = bound_reply(reply.text, limit_bytes, &[]);
    reply
}

fn split_question(question: &str) -> (String, Vec<Vec<&str>>) {
    let mut prose = String::new();
    let mut diffs = Vec::new();
    let mut fenced = None;
    let mut body = Vec::new();
    for line in question.split_terminator('\n') {
        match fenced {
            Some(is_diff) if line.trim_end() == "```" => {
                if is_diff {
                    diffs.push(std::mem::take(&mut body));
                }
                fenced = None;
            }
            Some(true) => body.push(line),
            Some(false) => {}
            None if let Some(fence) = line.trim().strip_prefix("```") => {
                fenced = Some(fence == "diff");
            }
            None => {
                prose.push_str(line);
                prose.push('\n');
            }
        }
    }
    (prose, diffs)
}

fn cited_tokens(prose: &str) -> Vec<(&str, bool)> {
    let mut chunks = prose.split('`');
    let mut result = Vec::new();
    while let Some(unquoted) = chunks.next() {
        result.extend(
            unquoted
                .split(|c: char| c.is_whitespace() || "()[]{}<>,;!?\"'".contains(c))
                .map(|token| (token.trim_end_matches('.'), false))
                .filter(|(token, _)| token.contains(['/', '\\', '.', ':'])),
        );
        if let Some(quoted) = chunks.next() {
            // A single opening backtick without a closing delimiter supplies no selector.
            if !chunks.clone().any(|_| true) {
                break;
            }
            result.push((quoted, true));
        }
    }
    result
}

fn path_spelling(path: &str) -> bool {
    path.contains(['/', std::path::MAIN_SEPARATOR, '.'])
        && !path.contains([':', '\0'])
        && Path::new(path)
            .components()
            .all(|piece| matches!(piece, Component::Normal(_) | Component::CurDir))
}

pub(super) fn read_path(
    root: &Path,
    scope: Option<&ignore::overrides::Override>,
    path: &str,
    limit: usize,
) -> Option<(String, String)> {
    if !path_spelling(path) || path.chars().any(char::is_control) {
        return None;
    }
    let ProjectRelativePathResolution::Existing { absolute, relative } =
        codestory_workspace::resolve_project_relative_path(root, Path::new(path)).ok()?
    else {
        return None;
    };
    if !in_scope(scope, &relative) || !discoverable_path(root, &absolute, &relative) {
        return None;
    }
    let mut buffer = Vec::new();
    let canonical_root = root.canonicalize().ok()?;
    let text = source_candidates::load_live(&canonical_root, &absolute, limit, &mut buffer)?;
    if codestory_indexer::structural::is_structural_candidate_path(&absolute)
        && !codestory_indexer::structural::is_structural_source_text(text.as_bytes())
    {
        return None;
    }
    Some((project_path(root, &absolute), text.to_owned()))
}

/// Check the same ignore stack as a normal lookup. Descend only through
/// ancestors of the requested path. Unrelated siblings do not affect admission.
pub(crate) fn discoverable_path(root: &Path, absolute: &Path, relative: &Path) -> bool {
    let depth = relative.components().count();
    if depth == 0 || !std::fs::symlink_metadata(absolute).is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    for directory in absolute.ancestors().skip(1).take(depth) {
        if !std::fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir()) {
            return false;
        }
    }
    let target = absolute.to_path_buf();
    walk_live_source(root)
        .max_depth(Some(depth))
        .filter_entry(move |entry| {
            target.starts_with(entry.path())
                || (cfg!(windows)
                    && codestory_workspace::workspace_relative_path(entry.path(), &target)
                        .is_some())
        })
        .build()
        .flatten()
        .any(|entry| {
            entry.file_type().is_some_and(|kind| kind.is_file())
                && (entry.path() == absolute
                    || (cfg!(windows)
                        && codestory_workspace::workspace_relative_path(entry.path(), absolute)
                            .is_some_and(|path| path.as_os_str().is_empty())))
        })
}

fn explicit_path(
    root: &Path,
    scope: Option<&ignore::overrides::Override>,
    token: &str,
) -> Option<Location> {
    let (path, target) = parse_selector(token)?;
    if matches!(target, Target::Symbol(_)) {
        return None;
    }
    let (path, text) = read_path(root, scope, path, MAX_FILE_BYTES as usize)?;
    let count = text.lines().count() as u32;
    let (first, last) = match target {
        Target::File => (1, count.min(8)),
        Target::Line(line) => (line, line),
        Target::Range(first, last) => (first, last),
        Target::Symbol(_) => return None,
    };
    if first == 0 || first > last || last > count || last - first >= MAX_SOURCE_LINES {
        return None;
    }
    Some(Location {
        path,
        text,
        lines: first..=last,
        origin: if matches!(target, Target::Line(_) | Target::Range(_, _)) && first == last {
            Origin::Line
        } else {
            Origin::Path
        },
    })
}

/// A relative import starts at its own package. Only an absolute name
/// can refer to a module at one of the project source roots.
fn module_stems(module: &str, importer: Option<&str>) -> Vec<String> {
    let name = module.trim_start_matches('.');
    if !name.split('.').all(identifier) {
        return Vec::new();
    }
    let stem = name.replace('.', "/");
    let levels = module.len() - name.len();
    if levels == 0 {
        return vec![stem.clone(), format!("src/{stem}"), format!("lib/{stem}")];
    }
    let Some(parent) = importer.and_then(|file| Path::new(file).ancestors().nth(levels)) else {
        return Vec::new();
    };
    if parent.as_os_str().is_empty() {
        return Vec::new();
    }
    vec![format!("{}/{stem}", parent.display())]
}

struct QualifiedName<'a> {
    spelling: &'a str,
    owner: CallableOwner<'a>,
    member: &'a str,
    module: Option<&'a str>,
}

fn identifier(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn qualified_name(text: &str) -> Option<QualifiedName<'_>> {
    if let Some((owner, member)) = text.strip_prefix("(*").and_then(|s| s.split_once(").")) {
        return (identifier(owner) && identifier(member)).then_some(QualifiedName {
            spelling: text,
            owner: CallableOwner::GoPointer(owner),
            member,
            module: None,
        });
    }
    if let Some((owner, member)) = text.split_once("::") {
        return (identifier(owner) && identifier(member)).then_some(QualifiedName {
            spelling: text,
            owner: CallableOwner::RustImpl(owner),
            member,
            module: None,
        });
    }
    let (qualifier, member) = text.rsplit_once('.')?;
    if qualifier.split('.').count() > 6 || !text.split('.').all(identifier) {
        return None;
    }
    // Only an unqualified class-style name justifies a repository walk.
    // Other dotted names must be supported by a matching module path.
    let (owner, module) = match qualifier.rsplit_once('.') {
        Some((module, class)) => (CallableOwner::PythonClass(class), Some(module)),
        None if qualifier
            .trim_start_matches('_')
            .starts_with(char::is_uppercase)
            && qualifier.contains(char::is_lowercase) =>
        {
            (CallableOwner::PythonClass(qualifier), None)
        }
        None => (CallableOwner::PythonModule(qualifier), Some(qualifier)),
    };
    Some(QualifiedName {
        spelling: text,
        owner,
        member,
        module,
    })
}

fn qualified_locations(
    root: &Path,
    scope: Option<&ignore::overrides::Override>,
    names: &[QualifiedName<'_>],
    importer: Option<&str>,
) -> Vec<Location> {
    let mut found = names.iter().map(|_| Vec::new()).collect::<Vec<_>>();
    let mut discovery = Vec::new();
    let mut resolved = 0;
    let mut parsed = 0;
    'names: for (i, name) in names.iter().enumerate() {
        if resolved + discovery.len() == MAX_LOCATIONS {
            break;
        }
        // pkg.queue.run can be a function in pkg/queue.py or a method on
        // class queue in pkg.py. Require a single declaration across both.
        let alternate = match name.owner {
            CallableOwner::PythonClass(class) => Some(QualifiedName {
                owner: CallableOwner::PythonModule(class),
                module: name.spelling.rsplit_once('.').map(|(path, _)| path),
                ..*name
            }),
            _ => None,
        };
        for candidate in std::iter::once(name).chain(&alternate) {
            let Some(module) = candidate.module else {
                continue;
            };
            for stem in module_stems(module, importer) {
                for suffix in [".py", "/__init__.py"] {
                    // A named module has a short list of exact paths. Share
                    // the name lookup budget across the allowed parses.
                    let path = format!("{stem}{suffix}");
                    let Some((path, text)) =
                        read_path(root, scope, &path, NAME_BYTES / NAME_PARSE_FILES)
                    else {
                        continue;
                    };
                    if parsed == NAME_PARSE_FILES {
                        found[i].clear();
                        break 'names;
                    }
                    parsed += 1;
                    if text.contains(name.member) {
                        record_declarations(&mut found[i], &path, &text, candidate);
                    }
                }
            }
        }
        if name.module.is_none() {
            discovery.push(i);
        } else if found[i].len() == 1 {
            resolved += 1;
        }
    }
    let limited =
        !discovery.is_empty() && find_named_files(root, scope, names, &mut found, &discovery);
    found
        .into_iter()
        .enumerate()
        .filter_map(|(i, mut matches)| {
            if matches.len() != 1 {
                return None;
            }
            let mut location = matches.pop()?;
            if let Origin::Declaration {
                limited: partial, ..
            } = &mut location.origin
            {
                *partial = limited && discovery.contains(&i);
            }
            Some(location)
        })
        .collect()
}

fn record_declarations(
    found: &mut Vec<Location>,
    path: &str,
    text: &str,
    name: &QualifiedName<'_>,
) {
    for lines in qualified_callable_ranges(text, &name.owner, name.member) {
        found.push(Location {
            path: path.into(),
            text: text.to_owned(),
            lines,
            origin: Origin::Declaration {
                spelling: name.spelling.to_owned(),
                limited: false,
            },
        });
        if found.len() > 1 {
            break;
        }
    }
}

/// Return whether the walk left part of the requested source scope unexamined.
fn find_named_files(
    root: &Path,
    scope: Option<&ignore::overrides::Override>,
    names: &[QualifiedName<'_>],
    found: &mut [Vec<Location>],
    discovery: &[usize],
) -> bool {
    let mut walk = walk_live_source(root);
    walk.sort_by_file_path(Path::cmp);
    let Ok(canonical_root) = root.canonicalize() else {
        return true;
    };
    let mut bytes = 0;
    let mut files = 0;
    let mut parsed = 0;
    let mut limited = false;
    let mut buffer = Vec::new();
    for (entry_no, entry) in walk.build().enumerate() {
        if entry_no == NAME_ENTRIES || files == NAME_FILES || bytes == NAME_BYTES {
            return true;
        }
        if discovery.iter().all(|&i| found[i].len() > 1) {
            break;
        }
        let Ok(entry) = entry else {
            limited = true;
            continue;
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !entry
                .path()
                .strip_prefix(root)
                .is_ok_and(|path| in_scope(scope, path))
        {
            continue;
        }
        let extension = entry.path().extension().and_then(|ext| ext.to_str());
        let possible = discovery
            .iter()
            .copied()
            .filter(|&i| found[i].len() <= 1 && extension == Some(names[i].owner.extension()))
            .collect::<Vec<_>>();
        if possible.is_empty() {
            continue;
        }
        files += 1;
        let text = source_candidates::load_live(
            &canonical_root,
            entry.path(),
            (NAME_BYTES - bytes).min(SOURCE_SCAN_FILE_BYTES),
            &mut buffer,
        );
        let Some(text) = text else {
            bytes += buffer.len();
            limited = true;
            continue;
        };
        bytes += text.len();
        for i in possible {
            let name = &names[i];
            if [name.owner.name(), name.member]
                .into_iter()
                .all(|word| word_offset(text, word).is_some())
            {
                if parsed == NAME_PARSE_FILES {
                    return true;
                }
                parsed += 1;
                record_declarations(&mut found[i], &project_path(root, entry.path()), text, name);
            }
        }
    }
    limited
}

fn diff_locations(
    root: &Path,
    scope: Option<&ignore::overrides::Override>,
    diff: &[&str],
) -> Option<Vec<Location>> {
    let mut input = diff.iter().copied().peekable();
    let mut file = None;
    let mut locations = Vec::new();
    while let Some(line) = input.next() {
        let header = line.strip_suffix('\r').unwrap_or(line);
        if header.starts_with("diff --git ") {
            file = None;
        } else if let Some(path) = header.strip_prefix("--- a/") {
            if input
                .next()?
                .trim_end_matches('\r')
                .strip_prefix("+++ b/")?
                != path
            {
                return None;
            }
            let (relative, text) = read_path(root, scope, path, SOURCE_SCAN_FILE_BYTES)?;
            file = Some((relative, text));
        } else if let Some(hunk) = header.strip_prefix("@@ -") {
            if locations.len() == MAX_HUNKS {
                return None;
            }
            let (before, rest) = hunk.split_once(" +")?;
            let (after, _) = rest.split_once(" @@")?;
            let (first, count) = hunk_range(before)?;
            let (_, new_count) = hunk_range(after)?;
            if first == 0
                || !(2..=MAX_SOURCE_LINES).contains(&count)
                || new_count > MAX_SOURCE_LINES + 2
            {
                return None;
            }
            let last = first.checked_add(count - 1)?;
            let (relative, text) = file.as_ref()?;
            let mut original = text.split_terminator('\n').skip((first - 1) as usize);
            let (mut old_seen, mut new_seen, mut context, mut removals) = (0, 0, 0, 0);
            while old_seen < count || new_seen < new_count {
                let current = input.next()?;
                let (marker, body) = current.split_at_checked(1)?;
                match marker {
                    " " | "-" if old_seen < count && original.next() == Some(body) => {
                        old_seen += 1;
                        if marker == " " {
                            context += 1;
                            new_seen += 1;
                        } else {
                            removals += 1;
                        }
                    }
                    "+" if new_seen < new_count => new_seen += 1,
                    _ => return None,
                }
            }
            if new_seen != new_count || context == 0 || removals == 0 {
                return None;
            }
            locations.push(Location {
                path: relative.clone(),
                text: text.clone(),
                lines: first..=last,
                origin: Origin::Diff,
            });
        } else if !header.is_empty() && !header.starts_with("index ") {
            return None;
        }
    }
    Some(locations)
}

fn hunk_range(encoded: &str) -> Option<(u32, u32)> {
    let (first, count) = encoded.split_once(',').unwrap_or((encoded, "1"));
    Some((first.parse().ok()?, count.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_long_requested_line_even_when_only_a_compact_header_fits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = format!("// {}", "é".repeat(1400));
        let padding = "// more code\n".repeat(16_000);
        std::fs::write(
            root.join("code.rs"),
            format!("fn run() {{\n{source}\n}}\n{padding}"),
        )
        .unwrap();
        let question = "Explain `code.rs:2` and its callers";
        let expected = format!("code.rs:2\n2: {source}\n");
        let reply = render(root, None, question, 1, Some(1), expected.len());
        assert_eq!(reply.text, expected);
        assert_eq!(reply.bodies.remaining, 0);
        assert!(reply.additional_question(question).is_empty());
        let mixed = reply.additional_question("Locate `code.rs:2` and `RetryDelay`");
        assert!(mixed.contains("RetryDelay") && !mixed.contains("code.rs"));
        for cap in [1, 10, 33, 120, expected.len() - 1] {
            let reply = render(root, None, question, 1, Some(1), cap);
            assert!(reply.text.len() <= cap && !reply.text.contains('é'));
        }
    }
}
