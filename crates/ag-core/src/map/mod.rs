//! @ag:role Deterministic repository structure mapper (`ag map`), `@ag:role`/`@ag:gotcha` scanner, and drift checker.
//! @ag:gotcha All stored/rendered paths must be normalized to POSIX `/` and `<!-- ag:manual -->` blocks preserved verbatim.

use ag_types::{AgError, AgResult, Config, Lease, MapOptions, MapReport, RepoMap, RepoMapFile};
use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::ast;
use crate::git::{self, FileBlobSnapshot};
use crate::repo::RepoContext;
use crate::store::Store;

const MANUAL_START_PREFIX: &str = "<!-- ag:manual:start";
const MANUAL_END_MARKER: &str = "<!-- ag:manual:end -->";

const DEFAULT_MANUAL_FLOWS: &str = r#"<!-- ag:manual:start section="flows" -->
## Core End-to-End Flows

Add domain-specific flows here. `ag map --write` and `ag promote` preserve this block verbatim.
<!-- ag:manual:end -->"#;

/// Rendered output files produced deterministically for a repository map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedMapBundle {
    pub report: MapReport,
    /// Map of repo-relative POSIX path -> full UTF-8 markdown contents (`STRUCTURE.md` + optional split sub-files).
    pub files: BTreeMap<String, String>,
}

/// Scans the repository, checks drift / missing annotations, and optionally writes `STRUCTURE.md` (and split files).
///
/// # Errors
/// Returns [`AgError::Git`] or [`AgError::Io`] on repository read or write failure.
pub fn generate_repo_map(
    ctx: &RepoContext,
    config: &Config,
    store: Option<&Store>,
    opts: MapOptions,
) -> AgResult<MapReport> {
    let span = tracing::info_span!(
        "repo_map",
        backend = "direct",
        op = "repo.map",
        write = opts.write,
        check = opts.check
    );
    let _enter = span.enter();

    let (head_sha, branch_opt) = git::head_commit_and_branch(&ctx.repo_root)
        .unwrap_or_else(|_| ("unborn".to_string(), Some("main".to_string())));
    let branch = branch_opt.unwrap_or_else(|| "detached".to_string());

    let tracked_blobs = git::read_head_or_worktree_blobs(&ctx.repo_root)?;
    let ignored_groups = git::scan_ignored_groups(&ctx.repo_root);
    let active_leases = if opts.include_leases {
        store
            .and_then(|s| s.list_active_leases(None).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let existing_main =
        std::fs::read_to_string(ctx.repo_root.join(&config.repo_map.output_path)).ok();
    let mut bundle = build_map_bundle(
        &branch,
        &head_sha,
        &tracked_blobs,
        ignored_groups,
        active_leases,
        existing_main.as_deref(),
        config,
    );

    // Compute drift against current on-disk files
    let mut drift = false;
    for (rel_path, expected_content) in &bundle.files {
        let full_path = ctx.repo_root.join(rel_path);
        match std::fs::read_to_string(&full_path) {
            Ok(on_disk) => {
                if normalize_newlines(&on_disk) != normalize_newlines(expected_content) {
                    drift = true;
                }
            }
            Err(_) => {
                drift = true;
            }
        }
    }
    bundle.report.drift_detected = drift;

    if opts.write {
        let mut wrote = Vec::new();
        for (rel_path, content) in &bundle.files {
            let full_path = ctx.repo_root.join(rel_path);
            if let Some(parent) = full_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| AgError::io(format!("creating {}", parent.display()), err))?;
            }
            std::fs::write(&full_path, content)
                .map_err(|err| AgError::io(format!("writing {}", full_path.display()), err))?;
            wrote.push(rel_path.clone());
        }
        bundle.report.wrote_files = wrote;
        bundle.report.drift_detected = false;
    }

    Ok(bundle.report)
}

/// Builds deterministic rendered `STRUCTURE.md` (and optional modular split files) purely in memory.
///
/// Used both by `ag map` and by `ag promote` (`auto_update_on_promote = true`) for conflict-free regeneration
/// inside the promoted commit tree.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_map_bundle(
    branch: &str,
    head_sha: &str,
    tracked_blobs: &[FileBlobSnapshot],
    ignored_groups: BTreeMap<String, usize>,
    active_leases: Vec<Lease>,
    existing_structure_md: Option<&str>,
    config: &Config,
) -> RenderedMapBundle {
    let include_ast = cfg!(feature = "ast-leases")
        && config.features.ast_leases
        && config.repo_map.include_ast_symbols;

    let mut map_files = Vec::with_capacity(tracked_blobs.len());
    let mut missing_annotations = Vec::new();

    for blob in tracked_blobs {
        let norm_path = normalize_posix(&blob.path);
        let text = std::str::from_utf8(&blob.bytes).ok();
        let (role, gotcha) = text.map_or((None, None), scan_header_annotations);

        if is_source_code_path(&norm_path) && role.is_none() {
            missing_annotations.push(norm_path.clone());
        }

        let symbols = if include_ast {
            text.map_or_else(Vec::new, |src| {
                ast::extract_public_symbol_labels(&norm_path, src)
            })
        } else {
            Vec::new()
        };

        map_files.push(RepoMapFile {
            path: norm_path,
            role,
            gotcha,
            symbols,
        });
    }

    map_files.sort_by(|a, b| a.path.cmp(&b.path));
    missing_annotations.sort();

    let manual_block = existing_structure_md
        .and_then(extract_manual_block)
        .unwrap_or_else(|| DEFAULT_MANUAL_FLOWS.to_string());

    let manual_flows = extract_manual_inner(&manual_block);

    let output_path = normalize_posix(&config.repo_map.output_path);
    let total_tracked_files = map_files.len();
    let should_split = config.repo_map.split_threshold_files > 0
        && total_tracked_files > config.repo_map.split_threshold_files;

    let mut rendered_files = BTreeMap::new();
    let mut split_files = Vec::new();

    let tree_section = if should_split {
        let grouped = group_files_by_area(&map_files);
        let mut overview = String::new();
        let _ = writeln!(
            overview,
            "## Modular Structure Index (split above {} files)\n",
            config.repo_map.split_threshold_files
        );
        let _ = writeln!(
            overview,
            "{}",
            render_directory_tree(&map_files, config.repo_map.max_depth)
        );
        let _ = writeln!(overview, "### Area Indexes");
        for (area, area_files) in &grouped {
            let sub_path = format!("docs/structure/{area}.md");
            split_files.push(sub_path.clone());
            let _ = writeln!(
                overview,
                "- [`{sub_path}`]({sub_path}) ({} files)",
                area_files.len()
            );
            let sub_md = render_area_subfile(area, area_files);
            rendered_files.insert(sub_path, sub_md);
        }
        if !ignored_groups.is_empty() {
            let _ = writeln!(overview, "\n{}", render_ignored_groups(&ignored_groups));
        }
        overview.trim_end().to_string()
    } else {
        render_inline_index(&map_files, &ignored_groups, config.repo_map.max_depth)
    };

    let mut main_md = String::new();
    let _ = writeln!(main_md, "# Repository Structure\n");
    let _ = writeln!(main_md, "<!-- ag:auto:start section=\"header\" -->");
    let _ = writeln!(
        main_md,
        "Branch: `{branch}` | Tracked files: `{total_tracked_files}`"
    );
    let _ = writeln!(main_md, "<!-- ag:auto:end -->\n");
    let _ = writeln!(main_md, "<!-- ag:auto:start section=\"tree\" -->");
    let _ = writeln!(main_md, "{tree_section}");
    let _ = writeln!(main_md, "<!-- ag:auto:end -->\n");
    let _ = writeln!(main_md, "{manual_block}");

    rendered_files.insert(output_path.clone(), main_md);

    let repo_map = RepoMap {
        branch: branch.to_string(),
        head: head_sha.to_string(),
        files: map_files,
        ignored_groups,
        active_leases,
        manual_flows,
    };

    let report = MapReport {
        map: repo_map,
        output_path,
        wrote_files: Vec::new(),
        drift_detected: false,
        missing_annotations,
        split_files,
        total_tracked_files,
    };

    RenderedMapBundle {
        report,
        files: rendered_files,
    }
}

/// Scans the first 30 lines of a source file for language-agnostic `@ag:role` and `@ag:gotcha` annotations.
#[must_use]
pub fn scan_header_annotations(source: &str) -> (Option<String>, Option<String>) {
    let mut role = None;
    let mut gotcha = None;

    for line in source.lines().take(30) {
        let stripped = strip_comment_prefix(line);
        if role.is_none() {
            if let Some(rest) = stripped.strip_prefix("@ag:role") {
                let val = clean_annotation_value(rest);
                if !val.is_empty() {
                    role = Some(val);
                }
            }
        }
        if gotcha.is_none() {
            if let Some(rest) = stripped.strip_prefix("@ag:gotcha") {
                let val = clean_annotation_value(rest);
                if !val.is_empty() {
                    gotcha = Some(val);
                }
            }
        }
        if role.is_some() && gotcha.is_some() {
            break;
        }
    }

    (role, gotcha)
}

fn strip_comment_prefix(line: &str) -> &str {
    let mut s = line.trim();
    for prefix in [
        "//! ", "//!", "/// ", "///", "// ", "//", "/* ", "/*", "* ", "*", "# ", "#", "-- ", "--",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    s
}

fn clean_annotation_value(raw: &str) -> String {
    raw.trim().trim_end_matches("*/").trim().to_string()
}

/// Extracts the verbatim `<!-- ag:manual:start ... --> ... <!-- ag:manual:end -->` block if present.
#[must_use]
pub fn extract_manual_block(doc: &str) -> Option<String> {
    let start = doc.find(MANUAL_START_PREFIX)?;
    let end_rel = doc[start..].find(MANUAL_END_MARKER)?;
    let end = start + end_rel + MANUAL_END_MARKER.len();
    Some(doc[start..end].to_string())
}

fn extract_manual_inner(manual_block: &str) -> Option<String> {
    let first_nl = manual_block.find('\n')?;
    let end = manual_block.rfind(MANUAL_END_MARKER)?;
    if end <= first_nl + 1 {
        return None;
    }
    let inner = manual_block[first_nl + 1..end].trim();
    (!inner.is_empty()).then(|| inner.to_string())
}

fn render_inline_index(
    files: &[RepoMapFile],
    ignored_groups: &BTreeMap<String, usize>,
    max_depth: usize,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", render_directory_tree(files, max_depth));
    let _ = writeln!(out, "### Annotated File Index");
    for f in files {
        let mut line = format!("- `{}`", f.path);
        if let Some(role) = &f.role {
            let _ = write!(line, " — {role}");
        }
        if let Some(gotcha) = &f.gotcha {
            let _ = write!(line, " *(gotcha: {gotcha})*");
        }
        if !f.symbols.is_empty() {
            let _ = write!(line, " `[{}]`", f.symbols.join(", "));
        }
        let _ = writeln!(out, "{line}");
    }
    if !ignored_groups.is_empty() {
        let _ = writeln!(out, "\n{}", render_ignored_groups(ignored_groups));
    }
    out.trim_end().to_string()
}

fn render_area_subfile(area: &str, files: &[&RepoMapFile]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Area Structure: `{area}`\n");
    let _ = writeln!(out, "<!-- ag:auto:start section=\"area\" -->");
    for f in files {
        let mut line = format!("- `{}`", f.path);
        if let Some(role) = &f.role {
            let _ = write!(line, " — {role}");
        }
        if let Some(gotcha) = &f.gotcha {
            let _ = write!(line, " *(gotcha: {gotcha})*");
        }
        if !f.symbols.is_empty() {
            let _ = write!(line, " `[{}]`", f.symbols.join(", "));
        }
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "<!-- ag:auto:end -->");
    out
}

fn render_directory_tree(files: &[RepoMapFile], max_depth: usize) -> String {
    let mut out = String::from("### Directory Tree\n```text\n");
    let mut seen_dirs = std::collections::BTreeSet::new();

    for f in files {
        let parts: Vec<&str> = f.path.split('/').collect();
        let dir_depth = parts.len().saturating_sub(1);
        for d in 1..=dir_depth.min(max_depth) {
            let prefix = parts[..d].join("/");
            if seen_dirs.insert(prefix) {
                let indent = "  ".repeat(d - 1);
                let _ = writeln!(out, "{indent}{}/", parts[d - 1]);
            }
        }
        if parts.len() <= max_depth {
            let indent = "  ".repeat(parts.len().saturating_sub(1));
            let name = parts.last().copied().unwrap_or(f.path.as_str());
            let _ = writeln!(out, "{indent}{name}");
        }
    }
    out.push_str("```\n");
    out
}

fn render_ignored_groups(ignored_groups: &BTreeMap<String, usize>) -> String {
    let mut out = String::from("### Ignored File Groups\n");
    for (group, count) in ignored_groups {
        let _ = writeln!(out, "- `{group}`: {count}");
    }
    out.trim_end().to_string()
}

fn group_files_by_area(files: &[RepoMapFile]) -> BTreeMap<String, Vec<&RepoMapFile>> {
    let mut grouped: BTreeMap<String, Vec<&RepoMapFile>> = BTreeMap::new();
    for f in files {
        let parts: Vec<&str> = f.path.split('/').collect();
        let area = match parts.as_slice() {
            [first, second, ..]
                if *first == "crates" || *first == "packages" || *first == "src" =>
            {
                format!("{first}-{second}")
            }
            [first, _, ..] => (*first).to_string(),
            _ => "root".to_string(),
        };
        grouped.entry(area).or_default().push(f);
    }
    grouped
}

/// Returns `true` for tracked source-code files that should carry `@ag:role` headers when `require_annotations = true`.
#[must_use]
pub fn is_source_code_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".java", ".c", ".cpp", ".h", ".hpp",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn normalize_posix(path: &str) -> String {
    if path.contains('\\') {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

fn normalize_newlines(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains("\r\n") {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_language_agnostic_annotations_within_first_30_lines() {
        let rust_src =
            "//! @ag:role Handles auth tokens\n//! @ag:gotcha Rotate keys daily\nfn main() {}\n";
        assert_eq!(
            scan_header_annotations(rust_src),
            (
                Some("Handles auth tokens".to_string()),
                Some("Rotate keys daily".to_string())
            )
        );

        let py_src = "#!/usr/bin/env python3\n# @ag:role ETL pipeline runner\n# @ag:gotcha Idempotent only on UTC dates\n";
        assert_eq!(
            scan_header_annotations(py_src),
            (
                Some("ETL pipeline runner".to_string()),
                Some("Idempotent only on UTC dates".to_string())
            )
        );

        // Beyond line 30 is ignored deterministically
        let mut late = "\n".repeat(31);
        late.push_str("// @ag:role Too late\n");
        assert_eq!(scan_header_annotations(&late), (None, None));
    }

    #[test]
    fn preserves_manual_block_and_splits_above_threshold() {
        let existing = "# Old\n<!-- ag:manual:start section=\"flows\" -->\nCustom flow A -> B\n<!-- ag:manual:end -->\n";
        let blobs = vec![
            FileBlobSnapshot {
                path: "crates\\a\\src\\lib.rs".to_string(),
                bytes: b"//! @ag:role Crate A\n".to_vec(),
            },
            FileBlobSnapshot {
                path: "crates/b/src/lib.rs".to_string(),
                bytes: b"//! @ag:role Crate B\n".to_vec(),
            },
            FileBlobSnapshot {
                path: "docs/README.md".to_string(),
                bytes: b"# Docs\n".to_vec(),
            },
        ];

        let mut cfg = Config::default();
        cfg.repo_map.split_threshold_files = 2;

        let bundle = build_map_bundle(
            "main",
            "1234567890abcdef",
            &blobs,
            BTreeMap::from([("target/".to_string(), 42)]),
            Vec::new(),
            Some(existing),
            &cfg,
        );

        assert_eq!(bundle.report.map.files[0].path, "crates/a/src/lib.rs");
        assert_eq!(bundle.report.split_files.len(), 3);
        let main_md = &bundle.files["STRUCTURE.md"];
        assert!(main_md.contains("Custom flow A -> B"));
        assert!(main_md.contains("docs/structure/crates-a.md"));
        assert!(main_md.contains("`target/`: 42"));
    }
}
