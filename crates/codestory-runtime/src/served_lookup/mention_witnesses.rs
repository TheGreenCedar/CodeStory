//! Exact source mentions expand focused lookup without implying a call binding.

use super::*;
use crate::callable_search::open_generation_index;
use crate::search_publication::{
    read_search_generation_completion, search_index_path_for_publication,
};

const CANDIDATES: usize = 24;
const VERIFIED_BYTES: u64 = 6 * 1024 * 1024;
const VERIFIED_FILE_BYTES: u64 = 768 * 1024;
const WITNESSES: usize = 3;

#[derive(PartialEq, Eq)]
struct Anchor {
    member: String,
    qualifier: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_mentions(
    out: &mut String,
    root: &Path,
    storage_path: &Path,
    index: &mut Index<'_>,
    question: &str,
    roots: &[NodeId],
    printed: Option<&Printed>,
    lines_left: &mut usize,
    max_bytes: usize,
) {
    let budget = if max_bytes == 0 {
        DEFAULT_MAX_BYTES / 3
    } else {
        max_bytes.saturating_sub(out.len()).min(max_bytes / 3)
    };
    if budget < 200 || roots.is_empty() {
        return;
    }
    let mut anchors = Vec::new();
    let mut ranges = Vec::new();
    for &id in roots {
        let Some(node) = index.store.get_node(id).ok().flatten() else {
            continue;
        };
        if let (Some(file), Some(start), Some(end)) =
            (node.file_node_id, node.start_line, node.end_line)
        {
            ranges.push((file.0, start, end));
        }
        if anchors.len() == 2 {
            continue;
        }
        let qualified = node
            .qualified_name
            .as_deref()
            .unwrap_or(&node.serialized_name);
        // A concrete declaration supplies its own spelling. Keep unqualified
        // uses of a short name as text only, including calls through a variable.
        let next = if printed.is_some() {
            name_segments(qualified)
                .last()
                .filter(|name| name.chars().all(identifier))
                .map(|name| Anchor {
                    member: name.to_string(),
                    qualifier: None,
                })
        } else {
            anchor(qualified, qualified)
        };
        if let Some(next) = next
            && !anchors.contains(&next)
        {
            anchors.push(next);
        }
    }
    if anchors.is_empty() {
        return;
    }
    let reader = || {
        let publication = index.store.get_complete_index_publication().ok()??;
        let dir = search_index_path_for_publication(storage_path, Some(&publication)).ok()?;
        read_search_generation_completion(&dir, &publication.generation_id)?;
        open_generation_index(&dir, &publication).ok()
    };
    let Some((_, reader)) = reader() else {
        if printed.is_some() {
            out.push_str("Implementation index unavailable for additional text references.\n");
            index.refresh_recommended = true;
        }
        return;
    };
    let coverage = reader.coverage;
    if printed.is_some()
        && (coverage.partial_files != 0
            || coverage.omitted_files != 0
            || coverage.omitted_definitions != 0)
    {
        let _ = writeln!(
            out,
            "Coverage: {} partially parsed files, {} omitted files, {} omitted definitions.",
            coverage.partial_files, coverage.omitted_files, coverage.omitted_definitions
        );
    }
    let specs = anchors
        .iter()
        .map(|anchor| (anchor.member.as_str(), anchor.qualifier.as_deref()))
        .collect::<Vec<_>>();
    let Ok(ranked) =
        reader.rank_reference_candidates(&specs, question, roots, CANDIDATES, |path| {
            in_scope(index.scope, Path::new(path))
        })
    else {
        if printed.is_some() {
            out.push_str("Additional text references unavailable.\n");
            index.refresh_recommended = true;
        }
        return;
    };
    // A known declaration needs use sites. A ranked candidate may own many
    // sites or none (nested helpers, module-level calls). Read each admitted
    // file once, including the target itself, and group its exact lines.
    if let Some(printed) = printed {
        let mut files = ranges.iter().map(|r| r.0).collect::<Vec<_>>();
        files.extend(
            ranked
                .hits
                .iter()
                .filter(|h| h.file_bytes <= VERIFIED_FILE_BYTES)
                .map(|h| h.file_id),
        );
        let mut seen = HashSet::new();
        let mut bytes_left = VERIFIED_BYTES;
        let mut matches = String::new();
        const LABEL: &str = "Text matches only (sample, binding unknown)\n";
        let show_source = *lines_left > 0;
        'files: for id in files {
            if !seen.insert(id) {
                continue;
            }
            let Some(home) = index.open(root, id) else {
                continue;
            };
            let Some(remaining) = bytes_left.checked_sub(home.text.len() as u64) else {
                break;
            };
            bytes_left = remaining;
            let path = &home.file.path;
            let mut previous = None;
            for (offset, line) in home.text.lines().enumerate() {
                let row = offset as u32 + 1;
                if printed.has_line(path, row)
                    || ranges
                        .iter()
                        .any(|&(f, start, end)| id == f && (start..=end).contains(&row))
                    || !anchors.iter().any(|a| exact_reference(line, a).is_some())
                {
                    continue;
                }
                let mut snippet = String::new();
                let owner = enclosing_scope(&home.definitions, row);
                let group = owner.map(|def| def.id);
                if previous != Some(group) || *lines_left == 0 {
                    let _ = write!(snippet, "== {}:{row}", printable(path));
                    if let Some(def) = owner {
                        let _ = write!(snippet, " {}", bounded(&def.qualified));
                    }
                    snippet.push('\n');
                    previous = Some(group);
                }
                if *lines_left > 0 {
                    let _ = writeln!(snippet, "{row}: {}", bounded(line));
                    *lines_left -= 1;
                }
                if LABEL.len() + matches.len() + snippet.len() > budget {
                    break 'files;
                }
                matches.push_str(&snippet);
                if show_source && *lines_left == 0 {
                    break 'files;
                }
            }
        }
        if !matches.is_empty() {
            out.push_str(LABEL);
            out.push_str(&matches);
        }
        return;
    }
    let residual = remaining_terms(question, &anchors);
    let mut verified = Vec::new();
    let mut opened = HashSet::new();
    let mut total = 0;
    let mut source_limit = false;
    for (rank, candidate) in ranked.hits.into_iter().enumerate() {
        if candidate.file_bytes > VERIFIED_FILE_BYTES {
            source_limit = true;
            continue;
        }
        if opened.insert(candidate.file_id) {
            total += candidate.file_bytes;
            if total > VERIFIED_BYTES {
                source_limit = true;
                break;
            }
        }
        let Some(home) = index.open(root, candidate.file_id) else {
            continue;
        };
        let Some(body) = home
            .text
            .get(candidate.start_byte as usize..candidate.end_byte as usize)
            .filter(|body| {
                home.file.path == candidate.path
                    && home.file.sha256 == candidate.file_sha256
                    && sha256_hex(body.as_bytes()) == candidate.body_sha256
            })
        else {
            continue;
        };
        if ranges.iter().any(|&(file, start, end)| {
            file == candidate.file_id && start <= candidate.start_line && end >= candidate.end_line
        }) {
            continue;
        }
        let member = candidate.name.rsplit([':', '.']).next().unwrap_or_default();
        if anchors.iter().any(|anchor| anchor.member == member) {
            continue;
        }
        let lines = body.lines().collect::<Vec<_>>();
        let exact_start = 1 + home.text.as_bytes()[..candidate.start_byte as usize]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count() as u32;
        if exact_start != candidate.start_line
            || exact_start + lines.len().saturating_sub(1) as u32 != candidate.end_line
        {
            continue;
        }
        let Some((line, spelling, score)) = best_reference(&lines, &anchors, &residual) else {
            continue;
        };
        let spelling = spelling.to_owned();
        verified.push((Reverse(score), rank, candidate, home, line, spelling));
    }
    verified.sort_unstable_by_key(|item| (item.0, item.1));
    let mut section =
        String::from("Text references in verified source (call binding unverified):\n");
    let mut excerpts = String::new();
    let mut shown = 0;
    let mut lines_left = *lines_left;
    let mut sites = HashSet::new();
    for (_, _, candidate, home, line, spelling) in &verified {
        if shown == WITNESSES {
            break;
        }
        let path = printable(&candidate.path);
        let line_number = candidate.start_line + *line as u32;
        if !sites.insert((candidate.file_id, line_number, spelling)) {
            continue;
        }
        let location = format!(
            "  {path}:{}-{} {} mentions {} on line {line_number}.\n",
            candidate.start_line,
            candidate.end_line,
            bounded(&candidate.name),
            bounded(spelling),
        );
        if section.len() + location.len() > budget {
            break;
        }
        section.push_str(&location);
        shown += 1;
        if lines_left == 0 {
            continue;
        }
        let Some(body) = home
            .text
            .get(candidate.start_byte as usize..candidate.end_byte as usize)
        else {
            continue;
        };
        let line_count = body.lines().count();
        // A reference can sit at the start or end of the behavior it explains.
        // Keep the whole owning function when the leading witness fits.
        let count = if shown == 1 && line_count <= 64 && body.len() + line_count * 12 < budget {
            lines_left.min(line_count)
        } else {
            lines_left.min(6).min(line_count)
        };
        let first = line.saturating_sub(count / 2).min(line_count - count);
        let source = body.lines().enumerate().skip(first).take(count);
        let mut snippet = format!("  {path}:{line_number}\n");
        for (offset, text) in source {
            let _ = writeln!(
                snippet,
                "    {}: {}",
                candidate.start_line + offset as u32,
                bounded(text)
            );
            lines_left -= 1;
        }
        excerpts.push_str(&snippet);
    }
    if shown == 0 {
        return;
    }
    if ranked.truncated || ranked.has_more || source_limit || verified.len() > shown {
        let note = "  Text reference search was bounded. Additional sites may exist.\n";
        if section.len() + note.len() <= budget {
            section.push_str(note);
        }
    }
    for line in excerpts.split_inclusive('\n') {
        if section.len() + line.len() > budget {
            break;
        }
        section.push_str(line);
    }
    out.push_str(&section);
}

fn anchor(display_name: &str, qualified_name: &str) -> Option<Anchor> {
    let member = display_name.rsplit([':', '.']).next()?;
    if member.len() < 3 || !member.chars().all(identifier) {
        return None;
    }
    let compound = member.contains('_')
        || member
            .as_bytes()
            .windows(2)
            .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase());
    let specific = member.len() >= 8 && compound;
    let qualifier = if specific {
        None
    } else {
        let mut parts = qualified_name
            .rsplit([':', '.'])
            .filter(|part| !part.is_empty());
        if parts.next()? != member {
            return None;
        }
        let receiver = parts.next()?;
        if receiver.len() < 2 || !receiver.chars().all(identifier) {
            return None;
        }
        Some(receiver.to_owned())
    };
    Some(Anchor {
        member: member.to_owned(),
        qualifier,
    })
}

fn identifier(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn exact_reference<'a>(line: &'a str, anchor: &Anchor) -> Option<&'a str> {
    for (position, name) in line.match_indices(&anchor.member) {
        let before = &line[..position];
        let after = &line[position + name.len()..];
        if before.ends_with(identifier) || after.starts_with(identifier) {
            continue;
        }
        let separator = ["::", "->", "."]
            .into_iter()
            .find(|sign| before.ends_with(sign));
        if let Some(qualifier) = &anchor.qualifier {
            let Some(separator) = separator else { continue };
            let receiver_side = &before[..before.len() - separator.len()];
            let Some(before_receiver) = receiver_side.strip_suffix(qualifier) else {
                continue;
            };
            if !before_receiver.ends_with(identifier) {
                return Some(&line[before_receiver.len()..position + name.len()]);
            }
        } else if let Some(separator) = separator {
            return Some(&line[position - separator.len()..position + name.len()]);
        } else if after.trim_start().starts_with('(') {
            return Some(name);
        }
    }
    None
}

fn remaining_terms(question: &str, anchors: &[Anchor]) -> BTreeSet<String> {
    let anchor_names = anchors
        .iter()
        .flat_map(|anchor| {
            std::iter::once(anchor.member.to_lowercase())
                .chain(anchor.qualifier.as_ref().map(|word| word.to_lowercase()))
        })
        .collect::<BTreeSet<_>>();
    question
        .split(|character: char| !identifier(character))
        .filter(|term| term.len() >= 4)
        .map(str::to_lowercase)
        .filter(|term| {
            !anchor_names.contains(term)
                && !matches!(
                    term.as_str(),
                    "does"
                        | "from"
                        | "have"
                        | "this"
                        | "what"
                        | "when"
                        | "where"
                        | "which"
                        | "with"
                )
        })
        .take(24)
        .collect()
}

fn best_reference<'a>(
    lines: &[&'a str],
    anchors: &[Anchor],
    remaining: &BTreeSet<String>,
) -> Option<(usize, &'a str, usize)> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(line, text)| {
            let spelling = anchors
                .iter()
                .find_map(|anchor| exact_reference(text, anchor))?;
            let start = line.saturating_sub(1);
            let end = (line + 3).min(lines.len());
            let context = lines[start..end].join(" ").to_lowercase();
            let score = remaining
                .iter()
                .filter(|word| context.contains(word.as_str()))
                .map(String::len)
                .sum();
            Some((line, spelling, score))
        })
        .max_by_key(|(line, _, score)| (*score, Reverse(*line)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_member_requires_an_exact_qualifier_and_long_names_can_use_member_syntax() {
        let read = anchor("Read", "module.Parser.Read").unwrap();
        let retry = anchor("RetryDelay", "Scheduler.RetryDelay").unwrap();
        assert_eq!(
            exact_reference("return Parser.Read(stream)", &read),
            Some("Parser.Read")
        );
        assert_eq!(
            exact_reference("return pkg::Parser::Read(stream)", &read),
            Some("Parser::Read")
        );
        assert_eq!(exact_reference("return Other.Read(stream)", &read), None);
        assert_eq!(
            exact_reference("return WrappedParser.Read(stream)", &read),
            None
        );
        assert_eq!(
            exact_reference("return Parser.ReadBuffer(stream)", &read),
            None
        );
        assert_eq!(
            exact_reference("return controller.RetryDelay(clock)", &retry),
            Some(".RetryDelay")
        );
        assert_eq!(
            exact_reference("return RetryDelay(clock)", &retry),
            Some("RetryDelay")
        );
    }
}
