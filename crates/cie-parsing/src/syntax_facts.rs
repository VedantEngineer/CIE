//! Collects the syntax facts a semantic provider needs (see `cie_core::syntax`).

use cie_core::syntax::{CallForm, CallSite, ImplSite, SupertraitSite, SyntaxFacts};
use tree_sitter::Node;

pub(crate) fn collect(root: Node, text: &str) -> SyntaxFacts {
    let mut facts = SyntaxFacts::default();
    // Iterative: untrusted input can nest arbitrarily deep.
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            // `cfg(any(..))` and macro patterns look like calls but are not.
            "attribute_item" | "inner_attribute_item" | "macro_definition" => continue,
            "call_expression" => {
                if let Some(function) = node.child_by_field_name("function") {
                    facts.calls.extend(callee(function, text));
                }
            }
            "token_tree" => macro_calls(node, text, &mut facts.calls),
            "impl_item" => facts.impls.extend(impl_site(node)),
            "trait_item" => supertraits(node, &mut facts.supertraits),
            _ => {}
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    facts.calls.sort_by_key(|c| c.start_byte);
    facts.impls.sort_by_key(|i| i.start_byte);
    facts
        .supertraits
        .sort_by_key(|s| (s.sub_byte, s.super_byte));
    facts
}

fn call(name: Node, form: CallForm, text: &str) -> CallSite {
    CallSite {
        name: text[name.byte_range()].to_owned(),
        start_byte: name.start_byte() as u32,
        end_byte: name.end_byte() as u32,
        form,
    }
}

fn callee(function: Node, text: &str) -> Option<CallSite> {
    match function.kind() {
        "identifier" => Some(call(function, CallForm::Free, text)),
        "generic_function" => callee(function.child_by_field_name("function")?, text),
        "scoped_identifier" => {
            let name = function.child_by_field_name("name")?;
            let form = match function.child_by_field_name("path").and_then(last_name) {
                Some(path) => CallForm::Path(text[path.byte_range()].to_owned()),
                None => CallForm::Free,
            };
            Some(call(name, form, text))
        }
        "field_expression" => {
            let name = function.child_by_field_name("field")?;
            (name.kind() == "field_identifier").then(|| call(name, CallForm::Method, text))
        }
        _ => None,
    }
}

/// Macro arguments are not parsed as expressions, so `name (` is taken as a call.
fn macro_calls(tree: Node, text: &str, out: &mut Vec<CallSite>) {
    let mut cursor = tree.walk();
    let tokens: Vec<Node> = tree.children(&mut cursor).collect();
    for (i, pair) in tokens.windows(2).enumerate() {
        let (name, args) = (pair[0], pair[1]);
        if name.kind() != "identifier"
            || args.kind() != "token_tree"
            || !text[args.byte_range()].starts_with('(')
        {
            continue;
        }
        let before = |n: usize| i.checked_sub(n).map(|j| &text[tokens[j].byte_range()]);
        let form = match before(1) {
            Some(".") => CallForm::Method,
            Some("::") => match before(2) {
                Some(path) => CallForm::Path(path.to_owned()),
                None => CallForm::Free,
            },
            Some("fn") => continue,
            _ => CallForm::Free,
        };
        out.push(call(name, form, text));
    }
}

/// The node of the last name in a type or path, without generic arguments.
fn last_name(mut node: Node) -> Option<Node> {
    loop {
        node = match node.kind() {
            "identifier" | "type_identifier" | "self" | "super" | "crate" => return Some(node),
            "scoped_identifier" | "scoped_type_identifier" => {
                return node.child_by_field_name("name");
            }
            "generic_type" | "reference_type" | "higher_ranked_trait_bound" => {
                node.child_by_field_name("type")?
            }
            "bracketed_type" => node.named_child(0)?,
            _ => return None,
        }
    }
}

fn impl_site(node: Node) -> Option<ImplSite> {
    let mut cursor = node.walk();
    // `impl !Send for T` states that the trait is not implemented.
    if node.children(&mut cursor).any(|c| c.kind() == "!") {
        return None;
    }
    Some(ImplSite {
        start_byte: node.start_byte() as u32,
        end_byte: node.end_byte() as u32,
        trait_byte: last_name(node.child_by_field_name("trait")?)?.start_byte() as u32,
        type_byte: last_name(node.child_by_field_name("type")?)?.start_byte() as u32,
    })
}

fn supertraits(node: Node, out: &mut Vec<SupertraitSite>) {
    let (Some(name), Some(bounds)) = (
        node.child_by_field_name("name"),
        node.child_by_field_name("bounds"),
    ) else {
        return;
    };
    let mut cursor = bounds.walk();
    for bound in bounds.named_children(&mut cursor) {
        if let Some(target) = last_name(bound) {
            out.push(SupertraitSite {
                sub_byte: name.start_byte() as u32,
                super_byte: target.start_byte() as u32,
            });
        }
    }
}
