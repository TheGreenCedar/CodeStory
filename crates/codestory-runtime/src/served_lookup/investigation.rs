use super::source_candidates::Focus;
use super::*;
use crate::callable_search::{
    self, CallableCoverage, is_test, literal_names, short_name, word_boundary,
};
use std::ops::Range;

const MAX_RESULTS: usize = 20;

// An identifier in the question outweighs a generic word in prose.
// Keep a verified requested implementation with its index evidence.
fn changed_targets<'a>(
    result: &'a callable_search::CallableSearchOutcome,
    question: &str,
) -> Option<Vec<(&'a str, &'a str)>> {
    if result.rejected.is_empty() {
        return None;
    }
    let mut words: HashSet<_> = literal_names(question).filter(|s| s.len() >= 3).collect();
    let explicit = !words.is_empty();
    if !explicit {
        words.extend(question.split(word_boundary).filter(|s| s.len() >= 3));
    }
    let requested = |path: &str, name: &str| {
        callable_search::matches_name(Path::new(path), short_name(name), &words)
    };
    if result
        .hits
        .iter()
        .any(|hit| requested(&hit.path, &hit.name))
    {
        return None;
    }
    let files: Vec<_> = result
        .rejected
        .iter()
        .filter(|(path, name)| requested(path, name))
        .map(|(path, name)| (path.as_str(), short_name(name)))
        .collect();
    (explicit || !files.is_empty()).then_some(files)
}

pub fn find_implementations(
    root: &Path,
    storage_path: &Path,
    question: &str,
    file_globs: &[String],
    limit: usize,
    body_lines: Option<usize>,
    max_bytes: usize,
) -> Result<LookupReply, ApiError> {
    if question.trim().is_empty() || question.len() > 4096 || !(1..=MAX_RESULTS).contains(&limit) {
        return Err(ApiError::invalid_argument(
            "expected a question of 1–4096 bytes and a limit of 1–20",
        ));
    }
    let scope = lookup_scope(root, file_globs)?;
    let mut explicit = super::explicit_source::render(
        root,
        scope.as_ref(),
        question,
        limit,
        body_lines,
        max_bytes,
    );
    let remaining_hits = limit - explicit.locations;
    let mut remaining_bytes = max_bytes;
    let mut named_missing = false;
    let (mut reply, live_query) = with_pinned_index(storage_path, |store| {
        let mut index = store.map(|s| Index::scoped(s, scope.as_ref()));
        let mut supplemental = None;
        let mut unresolved = true;
        if let Some(index) = &mut index {
            index.implicit = true;
            let mut related = String::new();
            let roots = explicit.relationship_roots(root, index, &mut related);
            let mut mentions = String::new();
            if !roots.is_empty() {
                list_relationships(
                    &mut related,
                    root,
                    index,
                    &roots,
                    limit,
                    &mut explicit.bodies,
                );
                unresolved = explicit.bodies.follow_ups.unresolved.is_some();
                super::mention_witnesses::append_mentions(
                    &mut mentions,
                    root,
                    storage_path,
                    index,
                    question,
                    &roots,
                    Some(&explicit.bodies.printed),
                    &mut explicit.bodies.remaining,
                    max_bytes,
                );
            }
            if !related.is_empty() {
                supplemental = Some(explicit.additional_question(question));
            }
            append_sections(&mut explicit.text, &[&related, &mentions], max_bytes);
        }
        if let Some((names, additional)) = explicit.answered_names(question) {
            if remaining_hits > 0
                && question.split(word_boundary).any(|term| {
                    term.eq_ignore_ascii_case("test") || term.eq_ignore_ascii_case("tests")
                })
            {
                let mut tests = String::new();
                let direct = append_test_mentions(
                    &mut tests,
                    root,
                    file_globs,
                    &names,
                    &BTreeSet::new(),
                    remaining_hits,
                );
                if let Some(index) = &mut index
                    && direct.len() < remaining_hits
                    && (max_bytes == 0 || explicit.text.len() + tests.len() < max_bytes)
                {
                    append_related_tests(
                        &mut tests,
                        root,
                        storage_path,
                        index,
                        &names,
                        &direct,
                        remaining_hits - direct.len(),
                    )?;
                }
                append_sections(&mut explicit.text, &[&tests], max_bytes);
            }
            if unresolved
                && additional.is_empty()
                && remaining_hits > 0
                && (max_bytes == 0 || explicit.text.len() < max_bytes)
            {
                let helpers = explicit.python_helpers(root, scope.as_ref(), remaining_hits);
                append_sections(&mut explicit.text, &[&helpers], max_bytes);
            }
            remaining_bytes = max_bytes.saturating_sub(explicit.text.len());
            if remaining_hits > 0
                && (max_bytes == 0 || remaining_bytes > 0)
                && !additional.is_empty()
            {
                return Ok((
                    lookup_reply(String::new(), remaining_bytes, index.as_ref(), &[]),
                    Some((additional, Focus::Related(explicit.helpers()))),
                ));
            }
            supplemental = Some(String::new());
        }
        // Never turn an exhausted finite budget into the zero (unlimited) sentinel.
        remaining_bytes = max_bytes.saturating_sub(explicit.text.len());
        if (remaining_hits == 0 || supplemental.as_deref() == Some(""))
            && index.is_none()
            && (max_bytes == 0 || remaining_bytes > 0)
        {
            return Ok((
                lookup_reply(
                    "No complete index; relationships unavailable.\n".into(),
                    remaining_bytes,
                    None,
                    &[],
                ),
                None,
            ));
        }
        let limit = remaining_hits;
        let body_lines = body_lines.map(|_| explicit.bodies.remaining);
        let question = supplemental.as_deref().unwrap_or(question);
        if limit == 0 || question.is_empty() || (max_bytes != 0 && remaining_bytes == 0) {
            return Ok((
                lookup_reply(String::new(), max_bytes, index.as_ref(), &[]),
                None,
            ));
        }
        let max_bytes = remaining_bytes;
        let unavailable = || {
            (
                lookup_reply(
                    "Implementation index unavailable.\n".into(),
                    max_bytes,
                    None,
                    &[],
                ),
                Some((question.to_owned(), Focus::Question)),
            )
        };
        let Some(mut index) = index else {
            return Ok(unavailable());
        };
        let result = callable_search::query(
            index.store,
            storage_path,
            root,
            question,
            limit,
            |path| in_scope(scope.as_ref(), Path::new(path)),
            || false,
        )?;
        let CallableCoverage::Ready {
            indexed_callables,
            partial_files,
            omitted_files,
            omitted_definitions,
        } = result.coverage
        else {
            return Ok(unavailable());
        };
        let named: Vec<_> = question
            .split(word_boundary)
            .filter(|word| {
                word.len() >= 3
                    && (word.contains('_') || word.chars().skip(1).any(char::is_uppercase))
            })
            .collect();
        let named_hit = callable_search::single_named_hit(&result.hits, question);
        let no_literal = !named.is_empty()
            && named.iter().all(|term| {
                result
                    .absent_terms
                    .iter()
                    .any(|absent| term.eq_ignore_ascii_case(absent))
            });
        // A suffix may identify a definition even though the literal term
        // has no posting. Start the existing live lookup at that file.
        let preferred = if no_literal {
            named_hit.map(|i| {
                let hit = &result.hits[i];
                vec![(hit.path.as_str(), short_name(&hit.name))]
            })
        } else {
            changed_targets(&result, question)
        };
        if let Some(files) = preferred {
            let live = super::source_candidates::live_candidates(
                root,
                question,
                file_globs,
                limit,
                body_lines,
                max_bytes,
                Focus::Preferred(&files),
            )?;
            if live.named || result.hits.is_empty() {
                let mut reply = lookup_reply(live.text, max_bytes, Some(&index), &[]);
                reply.refresh_recommended |= result.refresh_recommended;
                return Ok((reply, None));
            }
        }
        named_missing = no_literal && named_hit.is_none();
        let mut out = String::new();
        if named_missing {
            let _ = writeln!(
                out,
                "The implementation index had no matches for {}. Ranked locations match other words in the question.",
                bounded(&named.join(", "))
            );
        }
        let mut excerpts = Vec::new();
        let mut roots = Vec::new();
        let mut first_source = None;
        let line_budget = body_lines.unwrap_or(0);
        let mut remaining = line_budget.div_ceil(3);
        let mut whole_first = None;
        let mut stale = result.rejected.len();
        for (position, hit) in result.hits.iter().enumerate() {
            let Some(home) = index.open(root, hit.file_id) else {
                stale += 1;
                continue;
            };
            let Some(body) = verified_body(&home, hit) else {
                stale += 1;
                continue;
            };
            let path = printable(&hit.path);
            let _ = writeln!(
                out,
                "{}. {path}:{}-{} {}",
                roots.len() + 1,
                hit.start_line,
                hit.end_line,
                bounded(&hit.name)
            );
            first_source
                .get_or_insert_with(|| format!("follow-up: read {path}:{}\n", hit.start_line));
            roots.push(hit.node_id);
            if remaining == 0 || named_missing {
                continue;
            }
            let required = body.lines().count();
            // Keep a short first result whole, even when there are many
            // alternatives. Reserve at least half the lines for the rest
            // unless the question identifies one specific declaration.
            let slots = result.hits.len() + 1 - roots.len();
            let share =
                if roots.len() == 1 && (named_hit == Some(position) || required <= remaining / 2) {
                    remaining
                } else {
                    remaining.div_ceil(slots)
                };
            if roots.len() == 1 && required <= share {
                whole_first = Some(position);
            }
            let lines = share.min(required);
            remaining -= lines;
            // A declaration's indexed span can start just after modifiers
            // such as `export default`. Keep leading words for display only.
            // Punctuation can belong to a different statement on this line.
            let mut start = hit.start_byte as usize;
            let prefix = home.text[..start]
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .trim_start();
            if prefix.len() + body.lines().next().unwrap_or_default().len() <= MAX_CODE_CHARS
                && prefix
                    .split_whitespace()
                    .all(|word| !word.contains(word_boundary))
            {
                start -= prefix.len();
            }
            excerpts.push(Excerpt {
                home,
                bytes: start..hit.end_byte as usize,
                first: hit.start_line,
                name: &hit.name,
                header: format!("== {path}:{} {}\n", hit.start_line, bounded(&hit.name)),
                lines,
            });
        }
        if roots.is_empty() {
            out.push_str("No verified implementation matched the question. Try a literal identifier or file path.\n");
        }
        if !named_missing && !result.absent_terms.is_empty() {
            let mut absent = result.absent_terms;
            absent.sort_by_key(|term| Reverse(term.len()));
            absent.truncate(7);
            let _ = writeln!(
                out,
                "Lexical candidates. Terms absent from the implementation index: {}.",
                bounded(&absent.join(", "))
            );
        }
        if partial_files != 0
            || omitted_files != 0
            || omitted_definitions != 0
            || stale != 0
            || result.query_truncated
        {
            let _ = writeln!(
                out,
                "Coverage: {indexed_callables} indexed implementations; {partial_files} partially parsed files, {omitted_files} omitted files, {omitted_definitions} omitted definitions, {stale} unverified matches; query work limit reached: {}.",
                result.query_truncated
            );
        }
        if named_missing {
            let mut reply = lookup_reply(out, max_bytes, Some(&index), &[first_source.as_deref()]);
            reply.refresh_recommended |= result.refresh_recommended || stale > 0;
            return Ok((reply, Some((named.join(" "), Focus::Question))));
        }
        let mut related = String::new();
        append_call_witnesses(
            &mut related,
            root,
            &mut index,
            &roots,
            named_hit.map(|i| result.hits[i].node_id),
            question,
            (line_budget / 3).min(80),
        );
        let mut mentions = String::new();
        super::mention_witnesses::append_mentions(
            &mut mentions,
            root,
            storage_path,
            &mut index,
            question,
            &roots,
            None,
            &mut (line_budget / 3),
            max_bytes,
        );
        // One long first result must not displace every later declaration.
        let mut demand: Vec<_> = excerpts.iter().map(Excerpt::demand).collect();
        demand.extend([related.len(), mentions.len()]);
        let space = if max_bytes == 0 {
            usize::MAX
        } else {
            max_bytes.saturating_sub(out.len())
        };
        // Base the cutoff on the requested budget. The actual allocation
        // below still pays for every heading, even long unrelated paths.
        let protect_first = whole_first
            .is_some_and(|i| named_hit == Some(i) || max_bytes == 0 || demand[0] <= max_bytes / 2);
        let limits = excerpt_limits(space, demand, excerpts.len(), protect_first);
        let start = out.len();
        let mut shown = 0;
        for (excerpt, &cap) in excerpts.iter().zip(&limits) {
            shown += excerpt.append(&mut out, question, cap).saturating_sub(1);
        }
        // When splitting the budget leaves only headers, spend the combined
        // source allowance on the highest ranked location.
        if shown == 0 && excerpts.len() > 1 && excerpts.iter().any(|e| e.lines > 1) {
            let mut first = String::new();
            if excerpts[0].append(&mut first, question, limits[..excerpts.len()].iter().sum()) > 1 {
                out.truncate(start);
                out.push_str(&first);
            }
        }
        append_sections(&mut out, &[&related, &mentions], max_bytes);
        let mut reply = lookup_reply(out, max_bytes, Some(&index), &[first_source.as_deref()]);
        reply.refresh_recommended |= result.refresh_recommended || stale > 0;
        Ok((
            reply,
            roots
                .is_empty()
                .then(|| (question.to_owned(), Focus::Question)),
        ))
    })?;
    if let Some((terms, focus)) = live_query {
        let live = super::source_candidates::live_candidates(
            root,
            &terms,
            file_globs,
            remaining_hits,
            body_lines.map(|_| explicit.bodies.remaining),
            remaining_bytes,
            focus,
        )?;
        // A live definition supersedes a list matching only other words.
        reply.text = if named_missing && live.named {
            live.text
        } else {
            bound_reply(format!("{}{}", reply.text, live.text), remaining_bytes, &[])
        };
    }
    if !explicit.text.is_empty() {
        reply.text.insert_str(0, &explicit.text);
    }
    Ok(reply)
}

fn verified_body<'a>(home: &'a Verified, hit: &callable_search::CallableHit) -> Option<&'a str> {
    home.text
        .get(hit.start_byte as usize..hit.end_byte as usize)
        .filter(|body| {
            home.file.sha256 == hit.file_sha256 && sha256_hex(body.as_bytes()) == hit.body_sha256
        })
}

/// Allocate space before choosing the lines. Cutting a rendered prefix here
/// can drop the very condition or return value that made the excerpt useful.
struct Excerpt<'a> {
    home: Rc<Verified>,
    bytes: Range<usize>,
    first: u32,
    name: &'a str,
    header: String,
    lines: usize,
}

impl Excerpt<'_> {
    fn demand(&self) -> usize {
        // Reserve the width of the largest line number plus ": " per
        // line. Overestimating this can split a body that actually fits.
        let width = (self.first as usize + self.lines).max(1).ilog10() as usize + 3;
        self.header.len() + self.bytes.len() + width * self.lines + 1
    }

    fn append(&self, out: &mut String, question: &str, cap: usize) -> usize {
        let Some(space) = cap.checked_sub(self.header.len()) else {
            return 0;
        };
        let mut text = String::new();
        let shown = append_witness_lines(
            &mut text,
            question,
            &self.home,
            &self.home.text[self.bytes.clone()],
            (self.first, self.name),
            self.lines,
            space,
        );
        if !text.is_empty() {
            out.push_str(&self.header);
            out.push_str(&text);
        }
        shown
    }
}

fn append_witness_lines(
    out: &mut String,
    question: &str,
    home: &Verified,
    body: &str,
    (first, name): (u32, &str),
    budget: usize,
    bytes: usize,
) -> usize {
    use super::source_candidates::{question_terms, tokens};
    let lines: Vec<_> = body.lines().collect();
    if budget == 0 || lines.is_empty() {
        return 0;
    }
    let row = |i: usize| format!("{}: {}\n", first + i as u32, bounded(lines[i]));
    let signature = row(0);
    if signature.len() > bytes {
        return 0;
    }
    out.push_str(&signature);
    let bytes = bytes - signature.len();
    let count = (budget - 1).min(lines.len() - 1);
    if count == 0 || bytes == 0 {
        return 1;
    }
    if count == lines.len() - 1 {
        let full: String = (1..lines.len()).map(row).collect();
        if full.len() <= bytes {
            out.push_str(&full);
            return lines.len();
        }
    }
    let terms = question_terms(question);
    // Score only visible text. Preserve a literal name even if tokenizing
    // it produces several ordinary words that also occur elsewhere.
    let declared = short_name(name);
    let names: HashSet<_> = literal_names(question)
        .filter(|word| *word != declared)
        .collect();
    let hits: Vec<_> = lines
        .iter()
        .map(|line| {
            let visible = bounded(line);
            let literal = !names.is_empty()
                && visible
                    .split(word_boundary)
                    .any(|word| names.contains(word));
            (literal, tokens(&visible, &terms))
        })
        .collect();
    let focus = (1..lines.len())
        .max_by_key(|&i| (hits[i].0, hits[i].1.count_ones(), Reverse(i)))
        .unwrap();
    let groups = home.statements.get_or_init(|| {
        codestory_indexer::StatementGroups::parse(&home.file.absolute, &home.text)
            .unwrap_or_default()
    });
    let mut lengths = vec![None; lines.len()];
    let mut best = None;
    let last = first + lines.len() as u32 - 1;
    // Prefer consecutive complete statements with distinct matches. On ties
    // keep the containing decision instead of its isolated assignment.
    for group in &groups.0 {
        for (i, &(start, _)) in group.iter().enumerate() {
            if start <= first || start > last {
                continue;
            }
            let a = (start - first) as usize;
            let mut b = a;
            let mut used = 0;
            let mut found = 0;
            let mut literal = false;
            for &(_, end) in &group[i..] {
                if end > last || (end - start) as usize >= count {
                    break;
                }
                let next = (end - first) as usize + 1;
                for j in b..next {
                    used += *lengths[j].get_or_insert_with(|| row(j).len());
                    literal |= hits[j].0;
                    found |= hits[j].1;
                }
                b = next;
                if used > bytes {
                    break;
                }
                let score = (literal, found.count_ones(), b - a, Reverse(a));
                if (literal || (!hits[focus].0 && found != 0))
                    && best.as_ref().is_none_or(|(old, _)| score > *old)
                {
                    best = Some((score, a..b));
                }
            }
        }
    }
    let selected = best.map(|(_, range)| range).unwrap_or_else(|| {
        // Unsupported grammar or a single oversized statement. Keep a
        // contiguous window containing the best available line, even on a
        // short byte budget.
        let mut a = focus;
        let mut b = focus;
        let mut free = bytes;
        while b - a < count {
            let left = a > 1 && (b == lines.len() || focus - a < b - focus);
            let i = if left { a - 1 } else { b };
            let Some(rest) = free.checked_sub(row(i).len()) else {
                break;
            };
            free = rest;
            if left {
                a -= 1;
            } else {
                b += 1;
            }
        }
        a..b
    });
    let shown = selected.len() + 1;
    for i in selected {
        out.push_str(&row(i));
    }
    shown
}

/// Keep the first answer whole. If its short alternatives no longer fit
/// together, let them share the rest of the space with the call sites.
fn excerpt_limits(
    space: usize,
    mut demand: Vec<usize>,
    declarations: usize,
    protect_first: bool,
) -> Vec<usize> {
    if !protect_first || declarations == 0 || demand[0] > space {
        return section_limits(space, demand);
    }
    let fair = section_limits(space, demand.clone());
    if demand[0] == fair[0] {
        return fair;
    }
    let mut reserved = vec![0; demand.len()];
    let short_bytes: usize = (1..declarations)
        .filter(|&i| demand[i] == fair[i])
        .map(|i| demand[i])
        .sum();
    let keep_short = short_bytes <= space - demand[0];
    for i in 0..declarations {
        if i == 0 || (keep_short && demand[i] == fair[i]) {
            reserved[i] = std::mem::take(&mut demand[i]);
        }
    }
    let remaining = space - reserved.iter().sum::<usize>();
    for (cap, share) in reserved.iter_mut().zip(section_limits(remaining, demand)) {
        *cap += share;
    }
    reserved
}

/// Give each source of evidence space; return any spare bytes to longer sections.
fn section_limits(mut available: usize, mut limits: Vec<usize>) -> Vec<usize> {
    let mut order: Vec<_> = (0..limits.len()).collect();
    order.sort_by_key(|&i| limits[i]);
    for (rank, slot) in order.into_iter().enumerate() {
        limits[slot] = limits[slot].min(available / (limits.len() - rank));
        available -= limits[slot];
    }
    limits
}

fn append_sections(out: &mut String, sections: &[&str], max_bytes: usize) {
    let space = if max_bytes == 0 {
        usize::MAX
    } else {
        max_bytes.saturating_sub(out.len())
    };
    let limits = section_limits(space, sections.iter().map(|s| s.len()).collect());
    for (&section, cap) in sections.iter().zip(limits) {
        if cap > 0 {
            out.push_str(&bound_reply(section.to_string(), cap, &[]));
        }
    }
}

/// Answer one-hop questions in the same lookup. A connection crossing files
/// is particularly valuable because it is missing from the ranked function's body.
fn append_call_witnesses(
    out: &mut String,
    root: &Path,
    index: &mut Index<'_>,
    roots: &[NodeId],
    requested: Option<NodeId>,
    question: &str,
    mut lines_left: usize,
) {
    let mut seen_pairs = HashMap::new();
    let mut peers = Vec::new();
    let mut skipped = 0;
    let mut truncated = false;
    let terms: Vec<_> = question
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(|w| w.chars().take(5).collect::<String>().to_lowercase())
        .collect();
    for (rank, &id) in roots.iter().enumerate() {
        // For one identified implementation, show its callers and callees.
        // The callers' other dependencies are a second hop.
        if requested.is_some_and(|target| target != id) {
            continue;
        }
        let Ok(neighborhood) = index
            .store
            .get_bounded_lookup_calls(id, TrailDirection::Both, 96)
        else {
            skipped += 1;
            continue;
        };
        truncated |= neighborhood.truncated;
        let mut links = Vec::new();
        for edge in neighborhood.edges {
            let Some((caller, callee, line)) = index.verified_call(root, &edge) else {
                skipped += 1;
                continue;
            };
            let pair = (caller.definition().id, callee.definition().id);
            if let Some(previous_line) = seen_pairs.insert(pair, line) {
                truncated |= previous_line != line;
                continue;
            }
            let calls_out = caller.definition().id == id;
            let peer = if calls_out { &callee } else { &caller };
            let name = peer.definition().qualified.to_lowercase();
            let relevance = terms
                .iter()
                .filter(|term| name.contains(term.as_str()))
                .count();
            let priority = (
                caller.home.id != callee.home.id,
                relevance,
                calls_out,
                Reverse(rank),
            );
            let site = format!(
                "  {}:{line} {} -> {}\n",
                printable(caller.path()),
                bounded(&caller.definition().qualified),
                bounded(&callee.definition().qualified)
            );
            links.push((priority, site, if calls_out { callee } else { caller }));
        }
        links.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        truncated |= links.len() > 3;
        for (priority, site, peer) in links.into_iter().take(3) {
            if out.is_empty() {
                out.push_str(
                    "Call sites from the pinned index, verified against both endpoint files:\n",
                );
            }
            out.push_str(&site);
            if !roots.contains(&peer.definition().id) {
                peers.push((priority, peer));
            }
        }
    }
    if skipped != 0 || truncated {
        let _ = writeln!(
            out,
            "Partial call coverage. {skipped} unverified sites; additional sites omitted: {truncated}."
        );
    }
    peers.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.path().cmp(b.1.path()))
            .then_with(|| a.1.first.cmp(&b.1.first))
    });
    let mut shown = HashSet::new();
    for (_, peer) in peers {
        if lines_left == 0 {
            break;
        }
        if !peer.note.is_empty() || !shown.insert(peer.definition().id) {
            continue;
        }
        let first = peer.first;
        let count = (peer.last - first + 1) as usize;
        let body = peer
            .home
            .text
            .lines()
            .skip(first as usize - 1)
            .take(count)
            .collect::<Vec<_>>()
            .join("\n");
        let _ = writeln!(
            out,
            "== {}:{}-{} {}",
            printable(peer.path()),
            first,
            peer.last,
            bounded(&peer.definition().qualified)
        );
        lines_left -= append_witness_lines(
            out,
            question,
            &peer.home,
            &body,
            (first, &peer.definition().qualified),
            lines_left.min(48),
            usize::MAX,
        );
    }
}

pub fn changed_relationships(
    root: &Path,
    storage_path: &Path,
    file_globs: &[String],
    limit: usize,
    body_lines: Option<usize>,
    max_bytes: usize,
) -> Result<LookupReply, ApiError> {
    if !(1..=MAX_RESULTS).contains(&limit) {
        return Err(ApiError::invalid_argument(
            "expected a changed-file limit of 1–20",
        ));
    }
    let scope = lookup_scope(root, file_globs)?;
    let edits = codestory_workspace::read_tracked_edits(
        root,
        |path| in_scope(scope.as_ref(), path),
        limit,
        MAX_FILE_BYTES,
    )
    .map_err(|e| ApiError::invalid_argument(format!("Could not inspect tracked changes: {e}")))?;
    Ok(with_pinned_index(storage_path, |store| {
        let mut index = store.map(|s| Index::scoped(s, scope.as_ref()));
        let mut out = format!(
            "Tracked worktree changes against HEAD tree {}\n",
            edits.head_tree
        );
        if edits.files.is_empty() {
            out.push_str("No tracked changes in scope.\n");
        }
        if edits.omitted != 0 {
            let _ = writeln!(out, "{} changed paths omitted (--limit).", edits.omitted);
        }
        let mut remaining = body_lines.unwrap_or(0);
        let mut follow = None;
        let mut changed_names = BTreeSet::new();
        let mut modules = BTreeSet::new();
        for edit in edits.files {
            let path = printable(&project_path(root, &root.join(&edit.path)));
            let _ = writeln!(out, "== {path}");
            if edit.conflicted {
                out.push_str("Unresolved Git conflict; bindings unavailable.\n");
                continue;
            }
            let Ok(before) = edit.before else {
                out.push_str("HEAD contents unavailable.\n");
                continue;
            };
            let live = match codestory_workspace::resolve_project_relative_path(root, &edit.path) {
                Ok(ProjectRelativePathResolution::Existing { absolute, relative })
                    if relative == edit.path =>
                {
                    let Some((_, bytes)) = open_live(root, absolute) else {
                        out.push_str("Live source unavailable or exceeds the read limit.\n");
                        continue;
                    };
                    Some(bytes)
                }
                Ok(ProjectRelativePathResolution::Missing { .. }) => None,
                _ => {
                    out.push_str("Live path unavailable or redirected.\n");
                    continue;
                }
            };
            let old_bytes = before.as_deref().unwrap_or_default();
            let new_bytes = live.as_deref().unwrap_or_default();
            let (Ok(old), Ok(new)) = (
                std::str::from_utf8(old_bytes),
                std::str::from_utf8(new_bytes),
            ) else {
                out.push_str("Non-UTF-8 contents; source ranges unavailable.\n");
                continue;
            };
            if old.contains('\0') || new.contains('\0') {
                out.push_str("Binary contents; source ranges unavailable.\n");
                continue;
            }
            if edit.before_path != edit.path {
                let _ = writeln!(
                    out,
                    "Moved from {}",
                    printable(&edit.before_path.to_string_lossy())
                );
            }
            if live.is_none() {
                out.push_str("Removed from worktree.\n");
            }
            if before.is_none() && live.is_some() {
                out.push_str("Added since HEAD.\n");
            }
            let hunks = codestory_workspace::changed_line_ranges(old, new);
            if hunks.is_empty() {
                out.push_str("No text difference between HEAD and worktree.\n");
                continue;
            }
            let old_lines: Vec<_> = old.lines().collect();
            let new_lines: Vec<_> = new.lines().collect();
            let mut old_ranges = Vec::new();
            let mut new_ranges = Vec::new();
            for (a, b) in hunks.iter().take(32) {
                let _ = writeln!(
                    out,
                    "HEAD -{},{}  worktree +{},{}",
                    diff_line(a),
                    a.len(),
                    diff_line(b),
                    b.len()
                );
                follow.get_or_insert_with(|| {
                    format!(
                        "follow-up: read {path}:{}\n",
                        (b.start + 1).min(new_lines.len().max(1) as u32)
                    )
                });
                old_ranges.push(a.clone());
                new_ranges.push(b.clone());
                for (marker, span, lines) in [('-', a, &old_lines), ('+', b, &new_lines)] {
                    for row in span.clone().take(remaining.min(3)) {
                        if let Some(line) = lines.get(row as usize) {
                            let _ = writeln!(out, "{marker}{} {}", row + 1, bounded(line));
                            remaining -= 1;
                        }
                    }
                }
            }
            if hunks.len() > 32 {
                let _ = writeln!(out, "{} more hunks omitted.", hunks.len() - 32);
            }
            if let Some(index) = &mut index {
                let current = live
                    .as_ref()
                    .and_then(|bytes| matching_file(index.store, &root.join(&edit.path), bytes));
                let base = before.as_ref().and_then(|bytes| {
                    matching_file(index.store, &root.join(&edit.before_path), bytes)
                });
                let (file_id, ranges, source) = match (current, base) {
                    (Some(id), _) => (id, &new_ranges, "worktree"),
                    (None, Some(id)) => {
                        index.refresh_recommended = true;
                        (id, &old_ranges, "HEAD before edit")
                    }
                    (None, None) => {
                        index.refresh_recommended = true;
                        out.push_str(
                            "Neither side matches an indexed file; bindings unavailable.\n",
                        );
                        continue;
                    }
                };
                let names =
                    show_changed_callers(&mut out, root, index, file_id, ranges, source, limit);
                if !names.is_empty() {
                    for path in [&edit.before_path, &edit.path] {
                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                            modules.insert(test_name_key(stem));
                        }
                    }
                    changed_names.extend(names);
                }
            } else {
                out.push_str("No complete index; bindings unavailable.\n");
            }
        }
        if !changed_names.is_empty() {
            append_test_mentions(&mut out, root, file_globs, &changed_names, &modules, limit);
        }
        lookup_reply(out, max_bytes, index.as_ref(), &[follow.as_deref()])
    }))
}

fn diff_line(range: &Range<u32>) -> u32 {
    range.start + u32::from(!range.is_empty())
}

fn matching_file(store: &Store, path: &Path, bytes: &[u8]) -> Option<i64> {
    let row = store.get_file_by_path(path).ok()??;
    (store.get_file_content_hash(row.id).ok()?? == sha256_hex(bytes)).then_some(row.id)
}

fn show_changed_callers(
    out: &mut String,
    root: &Path,
    index: &mut Index<'_>,
    file_id: i64,
    ranges: &[Range<u32>],
    source: &str,
    limit: usize,
) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(definitions) = index.store.callable_definitions_for_file(file_id) else {
        out.push_str("Indexed declarations unavailable.\n");
        return names;
    };
    let overlaps = |first: u32, last: u32, h: &Range<u32>| {
        if h.is_empty() {
            first <= h.start && h.start < last
        } else {
            first <= h.end && h.start < last
        }
    };
    let mut seen = HashSet::new();
    let mut matched = 0;
    let mut sites = 0;
    let mut unavailable = 0;
    for def in definitions {
        let last = if def.end_col == 1 && def.end_line > def.start_line {
            def.end_line - 1
        } else {
            def.end_line
        };
        if !ranges.iter().any(|h| overlaps(def.start_line, last, h)) || !seen.insert(def.node_id) {
            continue;
        }
        matched += 1;
        if matched > limit {
            out.push_str("Additional affected declarations omitted (--limit).\n");
            break;
        }
        let _ = writeln!(
            out,
            "Affected {}:{}-{} ({source}; pinned index)",
            bounded(&def.name),
            def.start_line,
            last
        );
        if let Some(&name) = name_segments(&def.name).last() {
            names.push(name.to_string());
        }
        let Ok(edges) =
            index
                .store
                .get_bounded_lookup_calls(def.node_id, TrailDirection::Incoming, 128)
        else {
            unavailable += 1;
            continue;
        };
        if edges.truncated {
            out.push_str("Only a bounded set of indexed edges was inspected.\n");
        }
        let mut printed = HashSet::new();
        for edge in edges.edges {
            let source = edge.effective_source();
            if printed.contains(&source) || index.relationship_outside_scope(root, &edge) {
                continue;
            }
            if !is_certain(&edge) || !edge.candidate_targets.is_empty() {
                unavailable += 1;
                continue;
            }
            let Some(line) = edge.line.filter(|&line| line > 0) else {
                unavailable += 1;
                continue;
            };
            let Some(caller) = index
                .locate(root, source)
                .filter(|caller| caller.owns_callsite(&edge, line))
            else {
                unavailable += 1;
                continue;
            };
            printed.insert(source);
            if sites == limit {
                out.push_str("Additional pinned callers omitted (--limit).\n");
                break;
            }
            let snippet = caller
                .home
                .text
                .lines()
                .nth(line as usize - 1)
                .map(bounded)
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  caller {}:{line} {} | {snippet}",
                printable(caller.path()),
                bounded(&caller.definition().qualified)
            );
            sites += 1;
        }
    }
    if matched == 0 {
        out.push_str("No indexed implementation overlaps these hunks.\n");
    }
    if unavailable != 0 {
        let _ = writeln!(
            out,
            "{unavailable} caller binding(s) could not be verified."
        );
    }
    names
}

// In filenames, underscores separate words just like dots and dashes.
// Match "set_test" to "set" without giving "asset_test" the same priority.
fn test_name_key(name: &str) -> String {
    name.to_ascii_lowercase().replace('_', "-")
}

/// Dynamic test frameworks often leave no call edge. A literal in a live
/// test is a place to inspect, never a claim that the check passed or failed.
fn append_test_mentions(
    out: &mut String,
    root: &Path,
    globs: &[String],
    names: &BTreeSet<String>,
    modules: &BTreeSet<String>,
    limit: usize,
) -> HashMap<String, u32> {
    let mut direct = HashMap::new();
    let Ok(files) = live_walk(root, globs) else {
        return direct;
    };
    let Ok(canonical) = root.canonicalize() else {
        return direct;
    };
    // A class import on its own says nothing about the requested method.
    // Keep the owner's spelling for file selection, then show the member.
    let symbols: Vec<_> = names
        .iter()
        .flat_map(|s| s.split('.'))
        .map(test_name_key)
        .collect();
    let mut tests = Vec::new();
    let mut bounded_scan = false;
    for (i, path) in files.enumerate() {
        if i == 4096 {
            bounded_scan = true;
            break;
        }
        let relative = path.strip_prefix(root).unwrap_or(&path);
        if is_test(relative) {
            // Rank filenames before spending the read budget. Only a match in
            // the live test body can provide evidence about a changed name.
            let stem = test_name_key(&path.file_stem().unwrap_or_default().to_string_lossy());
            let matches = |name: &String| word_offset(&stem, name).is_some();
            let module_match = modules.iter().any(matches);
            let symbol_match = symbols.iter().any(matches);
            tests.push((!module_match, !symbol_match, path));
        }
    }
    const MAX_TEST_FILES: usize = 64;
    bounded_scan |= tests.len() > MAX_TEST_FILES;
    tests.sort_unstable();
    let mut bytes = Vec::new();
    for (_, _, path) in tests.into_iter().take(MAX_TEST_FILES) {
        let Some(text) =
            super::source_candidates::load_live(&canonical, &path, 128 * 1024, &mut bytes)
        else {
            bounded_scan = true;
            continue;
        };
        let members: Vec<_> = names
            .iter()
            .filter_map(|name| match name.split_once('.') {
                Some((owner, member)) => word_offset(text, owner).map(|_| member),
                None => Some(name.as_str()),
            })
            .collect();
        if members.is_empty() {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            if members.iter().any(|name| word_offset(line, name).is_some()) {
                if direct.is_empty() {
                    out.push_str("Test source mentioning a name (text matches, unexecuted):\n");
                }
                let relative = project_path(root, &path);
                let _ = writeln!(
                    out,
                    "  {}:{} {}",
                    printable(&relative),
                    i + 1,
                    bounded(line.trim())
                );
                direct.insert(relative, (i + 1) as u32);
                if direct.len() == limit {
                    return direct;
                }
                break;
            }
        }
    }
    if direct.is_empty() {
        out.push_str("No direct reference in the inspected tests.\n");
    }
    if bounded_scan {
        out.push_str("Test file search was bounded.\n");
    }
    direct
}

/// An indirect test can exercise a method through a public entry point.
/// Require a word from its owner so a shared name like `run` isn't enough.
fn append_related_tests(
    out: &mut String,
    root: &Path,
    storage_path: &Path,
    index: &mut Index<'_>,
    names: &BTreeSet<String>,
    direct: &HashMap<String, u32>,
    limit: usize,
) -> Result<(), ApiError> {
    use super::source_candidates::{question_terms, tokens};
    let owners = names
        .iter()
        .filter_map(|n| n.split_once('.').map(|(owner, _)| owner))
        .collect::<Vec<_>>();
    let terms = question_terms(&owners.join(" "));
    if terms.is_empty() {
        return Ok(());
    }
    let query = names
        .iter()
        .flat_map(|n| n.split('.'))
        .collect::<Vec<_>>()
        .join(" ");
    let matches = callable_search::query(
        index.store,
        storage_path,
        root,
        &query,
        limit,
        |path| is_test(Path::new(path)) && in_scope(index.scope, Path::new(path)),
        || false,
    )?;
    index.refresh_recommended |= matches.refresh_recommended;
    let mut first = true;
    for hit in matches.hits {
        if direct
            .get(&hit.path)
            .is_some_and(|line| (hit.start_line..=hit.end_line).contains(line))
        {
            continue;
        }
        let Some(home) = index.open(root, hit.file_id) else {
            continue;
        };
        let Some(body) = verified_body(&home, &hit) else {
            continue;
        };
        if tokens(&hit.name, &terms) == 0 && tokens(body, &terms) == 0 {
            continue;
        }
        if first {
            out.push_str("Possible tests (word matches only):\n");
            first = false;
        }
        let _ = writeln!(
            out,
            "  {}:{} {}",
            printable(&hit.path),
            hit.start_line,
            bounded(&hit.name)
        );
    }
    Ok(())
}
