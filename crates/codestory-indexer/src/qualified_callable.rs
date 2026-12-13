//! Source declarations for the exact owner/member forms accepted by live lookup.
//! No graph, symbol resolution, artifact cache, or repository scan runs here.

use crate::{Parser, TsNode, get_language_for_ext, walk_tree_nodes};

/// Each supported spelling carries the language and the owner the source must declare.
pub enum CallableOwner<'a> {
    GoPointer(&'a str),
    RustImpl(&'a str),
    PythonClass(&'a str),
    /// The caller has already checked the file against the named module.
    PythonModule(&'a str),
}

impl CallableOwner<'_> {
    pub fn name(&self) -> &str {
        match self {
            Self::GoPointer(name)
            | Self::RustImpl(name)
            | Self::PythonClass(name)
            | Self::PythonModule(name) => name,
        }
    }

    pub fn extension(&self) -> &str {
        match self {
            Self::GoPointer(_) => "go",
            Self::RustImpl(_) => "rs",
            Self::PythonClass(_) | Self::PythonModule(_) => "py",
        }
    }
}

fn parse(
    source: &str,
    extension: &str,
) -> Option<(crate::Tree, crate::languages::python::TypingDeclarations)> {
    let config = get_language_for_ext(extension)?;
    let mut parser = Parser::new();
    parser.set_language(&config.language).ok()?;
    let tree = parser.parse(source, None)?;
    let typing = crate::languages::python::typing_declarations(config.language_name, &tree, source);
    Some((tree, typing))
}

/// One-based source ranges starting on the name of each declaration with
/// the exact syntactic owner.
/// An empty result establishes no binding. The caller bounds the input bytes.
pub fn qualified_callable_ranges(
    source: &str,
    owner: &CallableOwner<'_>,
    name: &str,
) -> Vec<std::ops::RangeInclusive<u32>> {
    let Some((tree, typing)) = parse(source, owner.extension()) else {
        return Vec::new();
    };
    let matches_text = |node: Option<TsNode<'_>>, text: &str| {
        node.filter(|node| !node.has_error())
            .and_then(|node| node.utf8_text(source.as_bytes()).ok())
            == Some(text)
    };
    let mut lines = Vec::new();
    walk_tree_nodes(tree.root_node(), &mut |node| {
        let field = |name| node.child_by_field_name(name);
        if node.has_error() || !matches_text(field("name"), name) {
            return;
        }
        let correct = match owner {
            CallableOwner::GoPointer(owner) if node.kind() == "method_declaration" => {
                field("receiver").is_some_and(|receiver| {
                    let mut cursor = receiver.walk();
                    let mut parameters = receiver
                        .named_children(&mut cursor)
                        .filter(|child| child.kind() == "parameter_declaration");
                    parameters.next().is_some_and(|parameter| {
                        parameter.child_by_field_name("type").is_some_and(|ty| {
                            ty.kind() == "pointer_type" && matches_text(ty.named_child(0), owner)
                        })
                    }) && parameters.next().is_none()
                })
            }
            CallableOwner::RustImpl(owner) if node.kind() == "function_item" => {
                enclosing(node, "impl_item").is_some_and(|implementation| {
                    implementation.child_by_field_name("trait").is_none()
                        && matches_text(implementation.child_by_field_name("type"), owner)
                })
            }
            CallableOwner::PythonClass(owner) if node.kind() == "function_definition" => {
                enclosing(node, "class_definition").is_some_and(|class| {
                    enclosing(class, "module").is_some()
                        && matches_text(class.child_by_field_name("name"), owner)
                })
            }
            CallableOwner::PythonModule(_) if node.kind() == "function_definition" => {
                enclosing(node, "module").is_some()
            }
            _ => false,
        };
        if correct
            && !typing.is_declaration(node.start_position().row as u32 + 1)
            && let Some(named) = field("name")
        {
            let first = named.start_position().row as u32 + 1;
            let last = node.end_position().row as u32 + 1;
            lines.push(first..=last);
        }
    });
    lines
}

/// A spelling and its lexical owner suggest source to read. They do not
/// establish which Python callable will run.
pub enum PythonHelper {
    Local(std::ops::RangeInclusive<u32>),
    Import(String),
}

/// Follow direct calls in a single live declaration. Keep methods on the
/// enclosing class separate from top-level functions of the same name.
pub fn python_helpers(
    source: &str,
    lines: &std::ops::RangeInclusive<u32>,
    limit: usize,
) -> Vec<PythonHelper> {
    use crate::languages::python;
    let Some((tree, typing)) = parse(source, "py") else {
        return Vec::new();
    };
    let mut local = std::collections::HashMap::new();
    let mut selected = None;
    let text = |node: TsNode<'_>| node.utf8_text(source.as_bytes()).ok();
    walk_tree_nodes(tree.root_node(), &mut |node| {
        if node.kind() != "function_definition" || node.has_error() {
            return;
        }
        let range = node.start_position().row as u32 + 1..=node.end_position().row as u32 + 1;
        if typing.is_declaration(*range.start()) {
            return;
        }
        if &range == lines {
            selected = Some(node);
            return;
        }
        let method = enclosing(node, "class_definition").is_some_and(|class| {
            class.start_position().row < *lines.start() as usize
                && class.end_position().row + 1 >= *lines.end() as usize
        });
        if (method || enclosing(node, "module").is_some())
            && let Some(name) = node.child_by_field_name("name").and_then(text)
        {
            local
                .entry((method, name))
                .and_modify(|span| *span = None)
                .or_insert(Some(range));
        }
    });
    let Some(active) = selected else {
        return Vec::new();
    };
    let Some(body) = active.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut imports = python::collect_python_imported_module_bindings(tree.root_node(), source);
    let mut helpers = Vec::new();
    walk_tree_nodes(body, &mut |node| {
        if node.kind() != "call" || helpers.len() == limit {
            return;
        }
        let Some(call) = node.child_by_field_name("function").and_then(text) else {
            return;
        };
        let (method, name) = match call.split_once('.') {
            Some((owner, name)) if python::is_implicit_receiver(owner) => (true, name),
            Some(_) => return,
            None => (false, call),
        };
        let target = match local.remove(&(method, name)) {
            Some(Some(lines)) => PythonHelper::Local(lines),
            None if !method => {
                let Some(import) = imports.remove(name) else {
                    return;
                };
                PythonHelper::Import(import)
            }
            _ => return,
        };
        if method || !python::python_callable_has_local_binding_name(active, name, source) {
            helpers.push(target);
        }
    });
    helpers
}

fn enclosing<'tree>(node: TsNode<'tree>, kind: &str) -> Option<TsNode<'tree>> {
    let mut parent = node.parent();
    while let Some(current) = parent {
        if current.kind() == kind {
            return Some(current);
        }
        if !matches!(
            current.kind(),
            "block"
                | "declaration_list"
                | "decorated_definition"
                | "if_statement"
                | "elif_clause"
                | "else_clause"
        ) {
            return None;
        }
        parent = current.parent();
    }
    None
}
