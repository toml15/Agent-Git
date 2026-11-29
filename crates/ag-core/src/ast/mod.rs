//! @ag:role Lazy tree-sitter AST symbol extraction for symbol-level leases, AST diff summaries, and optional map symbols.
//! @ag:gotcha Falls back cleanly to empty symbol lists when `ast-leases` is disabled or for non-Rust file extensions.

use std::collections::BTreeMap;

/// A named symbol extracted from a source file's AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AstSymbol {
    /// Qualified display label (e.g. `fn parse_token`, `struct Lease`).
    pub label: String,
    /// Bare identifier name (e.g. `parse_token`, `Lease`).
    pub name: String,
    /// True if declared `pub`.
    pub is_pub: bool,
    /// Exact source slice hash/body for deterministic diff comparison.
    pub body: String,
}

/// Extracts named symbols from `source` when `ast-leases` is enabled and the extension is supported (`.rs`).
#[must_use]
#[cfg(feature = "ast-leases")]
pub fn extract_symbols(path: &str, source: &str) -> Vec<AstSymbol> {
    if !std::path::Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
    {
        return Vec::new();
    }

    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .is_err()
    {
        return Vec::new();
    }

    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };

    let bytes = source.as_bytes();
    let mut out = Vec::new();
    collect_rust_symbols(tree.root_node(), bytes, None, &mut out);
    out
}

/// No-op fallback when compiled without `feature = "ast-leases"`.
#[must_use]
#[cfg(not(feature = "ast-leases"))]
pub fn extract_symbols(_path: &str, _source: &str) -> Vec<AstSymbol> {
    Vec::new()
}

/// Returns public symbol labels for inclusion in deterministic repository maps.
#[must_use]
pub fn extract_public_symbol_labels(path: &str, source: &str) -> Vec<String> {
    extract_symbols(path, source)
        .into_iter()
        .filter(|s| s.is_pub)
        .map(|s| s.label)
        .collect()
}

/// Computes the deterministic sorted list of added, modified, or removed symbols between two file versions.
#[must_use]
pub fn changed_symbols_between(path: &str, old_source: &str, new_source: &str) -> Vec<String> {
    let old_map: BTreeMap<String, String> = extract_symbols(path, old_source)
        .into_iter()
        .map(|s| (s.label, s.body))
        .collect();
    let new_map: BTreeMap<String, String> = extract_symbols(path, new_source)
        .into_iter()
        .map(|s| (s.label, s.body))
        .collect();

    let mut changed = Vec::new();
    for (label, new_body) in &new_map {
        match old_map.get(label) {
            Some(old_body) if old_body == new_body => {}
            _ => changed.push(label.clone()),
        }
    }
    for label in old_map.keys() {
        if !new_map.contains_key(label) {
            changed.push(format!("-{label}"));
        }
    }
    changed.sort();
    changed
}

#[cfg(feature = "ast-leases")]
fn collect_rust_symbols(
    node: tree_sitter::Node<'_>,
    src: &[u8],
    impl_type: Option<&str>,
    out: &mut Vec<AstSymbol>,
) {
    let kind = node.kind();
    match kind {
        "function_item" => {
            if let Some(name) = child_field_text(node, "name", src) {
                let is_pub = has_visibility_modifier(node);
                let label = match impl_type {
                    Some(ty) => format!("fn {ty}::{name}"),
                    None => format!("fn {name}"),
                };
                out.push(AstSymbol {
                    label,
                    name,
                    is_pub,
                    body: node_text(node, src),
                });
            }
            return;
        }
        "struct_item" | "enum_item" | "trait_item" | "type_item" | "const_item" | "mod_item" => {
            if let Some(name) = child_field_text(node, "name", src) {
                let prefix = match kind {
                    "struct_item" => "struct",
                    "enum_item" => "enum",
                    "trait_item" => "trait",
                    "type_item" => "type",
                    "const_item" => "const",
                    _ => "mod",
                };
                let is_pub = has_visibility_modifier(node);
                out.push(AstSymbol {
                    label: format!("{prefix} {name}"),
                    name,
                    is_pub,
                    body: node_text(node, src),
                });
            }
            // Recurse into inline `mod foo { ... }` blocks to discover nested items
            if kind != "mod_item" {
                return;
            }
        }
        "impl_item" => {
            let ty_name = child_field_text(node, "type", src);
            if let Some(body_node) = node.child_by_field_name("body") {
                let mut cursor = body_node.walk();
                for child in body_node.children(&mut cursor) {
                    collect_rust_symbols(child, src, ty_name.as_deref(), out);
                }
            }
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_rust_symbols(child, src, impl_type, out);
    }
}

#[cfg(feature = "ast-leases")]
fn child_field_text(node: tree_sitter::Node<'_>, field: &str, src: &[u8]) -> Option<String> {
    let child = node.child_by_field_name(field)?;
    std::str::from_utf8(&src[child.byte_range()])
        .ok()
        .map(ToOwned::to_owned)
}

#[cfg(feature = "ast-leases")]
fn node_text(node: tree_sitter::Node<'_>, src: &[u8]) -> String {
    std::str::from_utf8(&src[node.byte_range()])
        .unwrap_or_default()
        .to_string()
}

#[cfg(feature = "ast-leases")]
fn has_visibility_modifier(node: tree_sitter::Node<'_>) -> bool {
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .any(|c| c.kind() == "visibility_modifier");
    found
}

#[cfg(all(test, feature = "ast-leases"))]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_diffs_rust_symbols() {
        let old = r"
pub struct Lease { id: String }
impl Lease {
    pub fn is_expired(&self) -> bool { false }
}
fn helper() -> usize { 1 }
";
        let new = r#"
pub struct Lease { id: String }
impl Lease {
    pub fn is_expired(&self) -> bool { true }
}
pub fn parse_token() -> &'static str { "ok" }
"#;
        let pub_syms = extract_public_symbol_labels("src/lib.rs", new);
        assert!(pub_syms.contains(&"struct Lease".to_string()));
        assert!(pub_syms.contains(&"fn Lease::is_expired".to_string()));
        assert!(pub_syms.contains(&"fn parse_token".to_string()));

        let diff = changed_symbols_between("src/lib.rs", old, new);
        assert!(diff.contains(&"fn Lease::is_expired".to_string()));
        assert!(diff.contains(&"fn parse_token".to_string()));
        assert!(diff.contains(&"-fn helper".to_string()));
        assert!(!diff.contains(&"struct Lease".to_string()));
    }

    #[test]
    fn unsupported_extension_falls_back_gracefully() {
        assert_eq!(extract_symbols("README.md", "# Hello"), Vec::new());
    }
}
