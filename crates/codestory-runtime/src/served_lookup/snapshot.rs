//! The same pinned publication as a question lookup, without a question.
//! Keep startup passive. Only emit coordinates and names, never source prose.
use super::*;
use crate::root_rank::{structural_path_rank, subsystem_key_for_path};
use codestory_store::FileRole;

pub fn repository_snapshot(
    root: &Path,
    storage_path: &Path,
    file_globs: &[String],
    limit: usize,
    max_bytes: usize,
) -> Result<LookupReply, ApiError> {
    let scope = lookup_scope(root, file_globs)?;
    with_pinned_index(storage_path, |store| {
        let Some(store) = store else {
            return Ok(lookup_reply(
                "No usable index. Replace --snapshot with --question 'describe the behavior' to search live source, or run codestory-cli index --core-only in the checkout.\n".into(),
                max_bytes, None, &[],
            ));
        };
        let mut index = Index::scoped(store, scope.as_ref());
        index.implicit = true;
        let mut rows = String::new();
        let mut count = 0;
        let mut shown = HashSet::new();
        for (id, role) in starting_files(root, &index)?.into_iter().take(limit * 3) {
            let Some(file) = index.open(root, id) else {
                continue;
            };
            let Some(definition) = starting_point(store, &file) else {
                continue;
            };
            let target = first_call(root, &mut index, definition.id);
            if !shown.insert(definition.id) && target.is_none() {
                continue;
            }
            let prefix = if role == FileRole::Test { "test " } else { "" };
            let _ = write!(
                rows,
                "{prefix}{}:{} {}",
                file.file.path, definition.start, definition.name
            );
            if let Some(target) = target {
                shown.insert(target.definition().id);
                let _ = write!(
                    rows,
                    " -> {}:{} {}",
                    target.path(),
                    target.first,
                    target.definition().name
                );
            }
            rows.push('\n');
            count += 1;
            if count >= limit || rows.len() >= max_bytes {
                break;
            }
        }
        let out = if rows.is_empty() {
            "No verified starting points in this selection.\n".into()
        } else {
            format!("Repository snapshot (sample, indexed calls with matching files)\n{rows}")
        };
        Ok(lookup_reply(out, max_bytes, Some(&index), &[]))
    })
}

// Rank the published inventory, never walk the checkout. Spread the first
// choices across components and reserve a lead for a test when one exists.
fn starting_files(root: &Path, index: &Index<'_>) -> Result<Vec<(i64, FileRole)>, ApiError> {
    let files = index
        .store
        .get_files()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut ranked = files
        .iter()
        .filter_map(|file| {
            let path = file.path.strip_prefix(root).ok()?;
            let role = FileRole::classify_path(path);
            if !matches!(
                role,
                FileRole::Source | FileRole::Entrypoint | FileRole::Test
            ) || !in_scope(index.scope, path)
                || !file.indexed
                || !file.complete
            {
                return None;
            }
            let relative = project_path(root, &file.path);
            if !safe_label(&relative) {
                return None;
            }
            let rank = (
                role == FileRole::Test,
                structural_path_rank(Some(role), Some(&relative)),
            );
            Some(((rank, Reverse(file.line_count), relative), file, role))
        })
        .collect::<Vec<_>>();
    ranked.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut components = HashSet::new();
    let mut order = Vec::new();
    let mut rest = Vec::new();
    let mut test = None;
    for ((_, _, path), file, role) in ranked {
        let row = (file.id, role);
        if role == FileRole::Test && test.is_none() {
            test = Some(row);
        } else if role != FileRole::Test
            && components.insert(subsystem_key_for_path(&file.language, Some(&path)))
        {
            order.push(row);
        } else {
            rest.push(row);
        }
    }
    order.extend(rest);
    if let Some(test) = test {
        order.insert(order.len().min(3), test);
    }
    Ok(order)
}

// Prefer an actual entry or a definition that connects to other code.
fn starting_point<'a>(store: &Store, file: &'a Verified) -> Option<&'a Definition> {
    let options = file
        .definitions
        .iter()
        .filter(|d| {
            !d.declaration_only
                && is_scope_kind(d.kind)
                && d.kind != NodeKind::MACRO
                && safe_label(&d.name)
        })
        .take(64);
    let ids: Vec<_> = options.clone().map(|d| d.id).collect();
    let calls = store.get_grounding_call_degrees(&ids).ok()?;
    options.max_by_key(|d| {
        let degree = calls.iter().find(|c| c.node_id == d.id);
        (
            d.name == "main",
            degree.map_or(0, |c| c.out_calls.saturating_add(c.production_in_calls)),
            d.end.saturating_sub(d.start),
            Reverse(d.start),
        )
    })
}

fn safe_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 180
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || "_./-$".contains(c))
}

fn first_call(root: &Path, index: &mut Index<'_>, id: NodeId) -> Option<Located> {
    let edges = index
        .store
        .get_bounded_lookup_calls(id, TrailDirection::Outgoing, 4)
        .ok()?
        .edges;
    edges.iter().find_map(|edge| {
        let (_, callee, _) = index.verified_call(root, edge)?;
        (!callee.definition().declaration_only
            && safe_label(callee.path())
            && safe_label(&callee.definition().name))
        .then_some(callee)
    })
}
