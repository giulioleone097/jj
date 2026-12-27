// Copyright 2026 The Jujutsu Authors
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Native N-level hierarchical Git submodule support for Jujutsu.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use futures::AsyncReadExt as _;
use jj_core::backend::BackendError;
use jj_core::backend::BackendResult;
use jj_core::backend::CommitId;
use jj_core::backend::TreeValue;
use jj_core::commit::Commit;
use jj_core::merged_tree::MergedTree;
use jj_core::merged_tree_builder::MergedTreeBuilder;
use jj_core::object_id::ObjectId as _;
use jj_core::repo_path::RepoPath;
use jj_core::repo_path::RepoPathBuf;
use jj_core::store::Store;
use jj_local_util::file_util;
use thiserror::Error;

use crate::git::get_git_backend;

/// Maximum allowed N-level submodule recursion depth generated from `jj.git_submodules.n_level.v1` v1.0.0.
pub const MAX_SUBMODULE_RECURSION_DEPTH: usize = 64;

/// Canonical `.gitmodules` file name at each repository root.
pub const GITMODULES_FILE_NAME: &str = ".gitmodules";

/// Canonical absorbed Git modules directory name inside a Git repository dir.
pub const ABSORBED_MODULES_DIR_NAME: &str = "modules";

/// Deterministic validation and algebraic errors for N-level Git submodules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubmoduleSpecError {
    /// Submodule subsection name in `.gitmodules` was empty.
    EmptySubmoduleName,
    /// Two `[submodule "<name>"]` sections declared the same logical name.
    DuplicateSubmoduleName(String),
    /// Submodule declaration omitted the required `path` key.
    MissingSubmodulePath(String),
    /// Submodule declaration omitted the required `url` key.
    MissingSubmoduleUrl(String),
    /// Submodule `path` was empty, absolute, or contained invalid characters.
    InvalidRelativePath(String),
    /// Submodule `path` contained a reserved or traversal segment (`.`, `..`, `.git`, `.jj`).
    ReservedPathSegment {
        /// Raw path string rejected by validation.
        path: String,
        /// Offending segment component.
        segment: String,
    },
    /// Two sibling submodules claimed identical or prefix-nested working-copy paths.
    OverlappingSubmodulePaths {
        /// First normalized relative path.
        first: String,
        /// Second normalized relative path.
        second: String,
    },
    /// Recursive submodule traversal detected a cycle in the `(module, commit)` spine.
    CycleDetected {
        /// Canonical module identifier or URL.
        module_key: String,
        /// Git commit hex ID forming the cycle.
        commit_id: String,
    },
    /// Recursive submodule traversal exceeded [`MAX_SUBMODULE_RECURSION_DEPTH`].
    RecursionLimitExceeded {
        /// Attempted recursion depth.
        depth: usize,
        /// Configured recursion ceiling.
        limit: usize,
    },
}

impl std::fmt::Display for SubmoduleSpecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptySubmoduleName => write!(f, "Submodule name in .gitmodules cannot be empty"),
            Self::DuplicateSubmoduleName(name) => {
                write!(f, "Duplicate submodule name in .gitmodules: '{name}'")
            }
            Self::MissingSubmodulePath(name) => {
                write!(f, "Submodule '{name}' is missing required 'path' entry")
            }
            Self::MissingSubmoduleUrl(name) => {
                write!(f, "Submodule '{name}' is missing required 'url' entry")
            }
            Self::InvalidRelativePath(path) => {
                write!(f, "Invalid relative submodule path: '{path}'")
            }
            Self::ReservedPathSegment { path, segment } => {
                write!(
                    f,
                    "Submodule path '{path}' contains reserved segment '{segment}'"
                )
            }
            Self::OverlappingSubmodulePaths { first, second } => {
                write!(f, "Overlapping submodule paths '{first}' and '{second}'")
            }
            Self::CycleDetected {
                module_key,
                commit_id,
            } => {
                write!(
                    f,
                    "Submodule recursion cycle detected for '{module_key}' at commit {commit_id}"
                )
            }
            Self::RecursionLimitExceeded { depth, limit } => {
                write!(f, "Submodule recursion depth {depth} exceeds limit {limit}")
            }
        }
    }
}

impl std::error::Error for SubmoduleSpecError {}

/// Zero-allocation byte-level check for reserved path segments (`""`, `"."`, `".."`, `".git"`, `".jj"`).
pub const fn is_reserved_segment_bytes(seg: &[u8]) -> bool {
    matches!(seg, b"" | b"." | b".." | b".git" | b".jj")
}

/// Classification result of zero-allocation byte-level relative path validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathBytesCheck {
    /// Path is valid, non-empty, relative, and free of reserved segments.
    Valid,
    /// Path is empty, starts/ends with `/`, contains `//`, `\`, or NUL bytes.
    InvalidSyntax,
    /// Path contains a reserved segment at byte range `(start, end)`.
    ReservedSegment(usize, usize),
}

/// Zero-allocation byte-level relative POSIX path validator (Theorem T1a kernel).
pub fn classify_relative_path_bytes(bytes: &[u8]) -> PathBytesCheck {
    let len = bytes.len();
    if len == 0 || bytes[0] == b'/' || bytes[len - 1] == b'/' {
        return PathBytesCheck::InvalidSyntax;
    }
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b == b'\\' || b == 0 {
            return PathBytesCheck::InvalidSyntax;
        }
        if b == b'/' {
            let seg = &bytes[seg_start..i];
            if seg.is_empty() {
                return PathBytesCheck::InvalidSyntax;
            }
            if is_reserved_segment_bytes(seg) {
                return PathBytesCheck::ReservedSegment(seg_start, i);
            }
            seg_start = i + 1;
        }
        i += 1;
    }
    let last_seg = &bytes[seg_start..len];
    if last_seg.is_empty() {
        return PathBytesCheck::InvalidSyntax;
    }
    if is_reserved_segment_bytes(last_seg) {
        return PathBytesCheck::ReservedSegment(seg_start, len);
    }
    PathBytesCheck::Valid
}

/// Zero-allocation byte-level prefix overlap check between two normalized relative POSIX paths.
pub fn paths_overlap_bytes(a: &[u8], b: &[u8]) -> bool {
    let min_len = if a.len() < b.len() { a.len() } else { b.len() };
    let mut i = 0usize;
    while i < min_len {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    if a.len() == b.len() {
        true
    } else if a.len() < b.len() {
        b[a.len()] == b'/'
    } else {
        a[b.len()] == b'/'
    }
}

/// Zero-allocation cycle and depth-bound check over `(module_fingerprint, commit_fingerprint)` spine.
pub fn can_descend_fingerprint_spine(
    spine: &[(u64, u64)],
    limit: usize,
    candidate: (u64, u64),
) -> Result<(), bool> {
    if spine.len() + 1 > limit {
        // `Err(true)` indicates recursion depth ceiling reached.
        return Err(true);
    }
    let mut i = 0usize;
    while i < spine.len() {
        if spine[i].0 == candidate.0 && spine[i].1 == candidate.1 {
            // `Err(false)` indicates cycle detected.
            return Err(false);
        }
        i += 1;
    }
    Ok(())
}

/// Zero-allocation bottom-up Merkle spine step kernel (Theorem T2 kernel).
///
/// Returns `(next_commit_token, next_local_dirty, did_change)`.
pub const fn merkle_spine_step_kernel(
    current_commit: u64,
    local_dirty: bool,
    any_child_changed: bool,
    minted_commit: u64,
) -> (u64, bool, bool) {
    let changed = local_dirty || any_child_changed;
    if changed {
        (minted_commit, false, true)
    } else {
        (current_commit, false, false)
    }
}

/// Validated declaration of a single Git submodule parsed from `.gitmodules`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmoduleConfigEntry {
    /// Logical submodule name from `[submodule "<name>"]` (used under `.git/modules/<name>`).
    pub name: String,
    /// Validated relative POSIX path within the containing repository's tree.
    pub path: String,
    /// Raw or relative remote URL configured in `.gitmodules`.
    pub url: String,
    /// Optional tracked branch configured in `.gitmodules`.
    pub branch: Option<String>,
}

/// Returns `true` if `segment` is empty or matches a reserved VCS/traversal component.
pub fn is_reserved_path_segment(segment: &str) -> bool {
    is_reserved_segment_bytes(segment.as_bytes())
}

/// Validates a relative POSIX submodule path or logical module name path against traversal.
pub fn validate_relative_submodule_path(raw: &str) -> Result<String, SubmoduleSpecError> {
    match classify_relative_path_bytes(raw.as_bytes()) {
        PathBytesCheck::Valid => Ok(raw.to_string()),
        PathBytesCheck::InvalidSyntax => {
            Err(SubmoduleSpecError::InvalidRelativePath(raw.to_string()))
        }
        PathBytesCheck::ReservedSegment(start, end) => {
            Err(SubmoduleSpecError::ReservedPathSegment {
                path: raw.to_string(),
                segment: raw[start..end].to_string(),
            })
        }
    }
}

/// Returns `true` if two normalized relative POSIX paths are equal or one is an ancestor directory of the other.
pub fn paths_overlap(a: &str, b: &str) -> bool {
    paths_overlap_bytes(a.as_bytes(), b.as_bytes())
}

/// Validates a list of parsed [`SubmoduleConfigEntry`] items and sorts them deterministically by `path`.
pub fn validate_submodule_entries(
    entries: Vec<SubmoduleConfigEntry>,
) -> Result<Vec<SubmoduleConfigEntry>, SubmoduleSpecError> {
    let mut validated: Vec<SubmoduleConfigEntry> = Vec::with_capacity(entries.len());
    for mut entry in entries {
        let trimmed_name = entry.name.trim();
        if trimmed_name.is_empty() {
            return Err(SubmoduleSpecError::EmptySubmoduleName);
        }
        drop(validate_relative_submodule_path(trimmed_name)?);
        entry.name = trimmed_name.to_string();
        entry.path = validate_relative_submodule_path(entry.path.trim())?;
        let trimmed_url = entry.url.trim();
        if trimmed_url.is_empty() {
            return Err(SubmoduleSpecError::MissingSubmoduleUrl(entry.name));
        }
        entry.url = trimmed_url.to_string();
        for prev in &validated {
            if prev.name == entry.name {
                return Err(SubmoduleSpecError::DuplicateSubmoduleName(entry.name));
            }
            if paths_overlap(&prev.path, &entry.path) {
                return Err(SubmoduleSpecError::OverlappingSubmodulePaths {
                    first: prev.path.clone(),
                    second: entry.path,
                });
            }
        }
        validated.push(entry);
    }
    validated.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(validated)
}

#[derive(Default)]
struct RawSubmoduleDraft {
    name: String,
    path: Option<String>,
    url: Option<String>,
    branch: Option<String>,
}

/// Parses a `.gitmodules` blob into validated, deterministically ordered [`SubmoduleConfigEntry`] items.
pub fn parse_gitmodules_bytes(
    bytes: &[u8],
) -> Result<Vec<SubmoduleConfigEntry>, SubmoduleSpecError> {
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => std::borrow::Cow::Borrowed(s),
        Err(_) => String::from_utf8_lossy(bytes),
    };
    let mut drafts: Vec<RawSubmoduleDraft> = Vec::new();
    let mut active_idx: Option<usize> = None;

    for raw_line in text.lines() {
        let line = strip_unquoted_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            active_idx = None;
            let header = line[1..line.len() - 1].trim();
            if let Some(sub_name) = parse_submodule_section_header(header)? {
                drafts.push(RawSubmoduleDraft {
                    name: sub_name,
                    path: None,
                    url: None,
                    branch: None,
                });
                active_idx = Some(drafts.len() - 1);
            }
            continue;
        }
        if let (Some(idx), Some((raw_key, raw_val))) = (active_idx, line.split_once('=')) {
            let key = raw_key.trim().to_ascii_lowercase();
            let val = unquote_git_config_value(raw_val.trim());
            let draft = &mut drafts[idx];
            match key.as_str() {
                "path" => draft.path = Some(val),
                "url" => draft.url = Some(val),
                "branch" if !val.is_empty() => {
                    draft.branch = Some(val);
                }
                _ => {}
            }
        }
    }

    let mut entries = Vec::with_capacity(drafts.len());
    for RawSubmoduleDraft {
        name,
        path,
        url,
        branch,
    } in drafts
    {
        let Some(path) = path else {
            return Err(SubmoduleSpecError::MissingSubmodulePath(name));
        };
        let Some(url) = url else {
            return Err(SubmoduleSpecError::MissingSubmoduleUrl(name));
        };
        entries.push(SubmoduleConfigEntry {
            name,
            path,
            url,
            branch,
        });
    }
    validate_submodule_entries(entries)
}

fn strip_unquoted_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && (ch == '#' || ch == ';') {
            return &line[..idx];
        }
    }
    line
}

fn parse_submodule_section_header(header: &str) -> Result<Option<String>, SubmoduleSpecError> {
    let Some(quote_start) = header.find('"') else {
        return Ok(None);
    };
    let section_kind = header[..quote_start].trim();
    if !section_kind.eq_ignore_ascii_case("submodule") {
        return Ok(None);
    }
    let after_open = &header[quote_start + 1..];
    if !after_open.ends_with('"') {
        return Err(SubmoduleSpecError::EmptySubmoduleName);
    }
    let inner = &after_open[..after_open.len() - 1];
    let unescaped = unescape_git_string(inner);
    if unescaped.trim().is_empty() {
        return Err(SubmoduleSpecError::EmptySubmoduleName);
    }
    Ok(Some(unescaped))
}

fn unquote_git_config_value(val: &str) -> String {
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        unescape_git_string(&val[1..val.len() - 1])
    } else {
        unescape_git_string(val)
    }
}

fn unescape_git_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Resolves a potentially relative `.gitmodules` URL (`./foo` or `../foo`) against the parent repo URL.
pub fn resolve_submodule_url(parent_url: &str, child_url: &str) -> String {
    if !(child_url.starts_with("./") || child_url.starts_with("../")) {
        return child_url.to_string();
    }
    let mut base = parent_url.trim_end_matches('/').to_string();
    let mut rel = child_url;
    while !rel.is_empty() {
        if let Some(rest) = rel.strip_prefix("./") {
            rel = rest;
        } else if let Some(rest) = rel.strip_prefix("../") {
            rel = rest;
            if let Some(pos) = base.rfind(['/', ':']) {
                base.truncate(pos);
            }
        } else {
            break;
        }
    }
    if base.is_empty() {
        rel.to_string()
    } else {
        format!("{base}/{rel}")
    }
}

/// Constructive cycle and recursion-depth guard across an N-level submodule spine (Theorem T1b).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmoduleCycleGuard {
    spine: Vec<(String, String)>,
    limit: usize,
}

impl Default for SubmoduleCycleGuard {
    fn default() -> Self {
        Self::new(MAX_SUBMODULE_RECURSION_DEPTH)
    }
}

impl SubmoduleCycleGuard {
    /// Creates an empty root cycle guard with the given depth ceiling.
    pub fn new(limit: usize) -> Self {
        Self {
            spine: Vec::new(),
            limit,
        }
    }

    /// Current nesting depth (`0` at superproject root).
    pub fn depth(&self) -> usize {
        self.spine.len()
    }

    /// Attempts to descend into `(module_key, commit_id)`, rejecting cycles and depth overflows.
    pub fn descend(&self, module_key: &str, commit_id: &str) -> Result<Self, SubmoduleSpecError> {
        let next_depth = self.spine.len() + 1;
        if next_depth > self.limit {
            return Err(SubmoduleSpecError::RecursionLimitExceeded {
                depth: next_depth,
                limit: self.limit,
            });
        }
        if self.spine.iter().any(|(m, _)| m == module_key) {
            return Err(SubmoduleSpecError::CycleDetected {
                module_key: module_key.to_string(),
                commit_id: commit_id.to_string(),
            });
        }
        let mut next_spine = self.spine.clone();
        next_spine.push((module_key.to_string(), commit_id.to_string()));
        Ok(Self {
            spine: next_spine,
            limit: self.limit,
        })
    }
}

/// Pure N-ary Merkle node state used to plan and verify lazy bottom-up snapshotting (Theorem T2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmoduleMerkleNode {
    /// Logical submodule name.
    pub name: String,
    /// Relative path inside parent repository.
    pub rel_path: String,
    /// Current recorded gitlink commit ID hex.
    pub commit_id: String,
    /// Whether files directly inside this submodule working tree are modified.
    pub local_dirty: bool,
    /// Nested child submodules at depth `k + 1`.
    pub children: Vec<Self>,
}

impl SubmoduleMerkleNode {
    /// Returns `true` iff this node or any descendant at arbitrary depth `N` is dirty.
    pub fn has_dirty_descendant(&self) -> bool {
        self.local_dirty || self.children.iter().any(Self::has_dirty_descendant)
    }
}

/// Evaluates lazy bottom-up Merkle snapshotting across an N-level [`SubmoduleMerkleNode`] tree.
pub fn evaluate_merkle_spine<F>(
    node: &SubmoduleMerkleNode,
    mint_commit: &mut F,
) -> (SubmoduleMerkleNode, bool)
where
    F: FnMut(&str, &str, &[(String, String)]) -> String,
{
    let mut updated_children = Vec::with_capacity(node.children.len());
    let mut any_child_changed = false;
    for child in &node.children {
        let (child_next, child_changed) = evaluate_merkle_spine(child, mint_commit);
        if child_changed {
            any_child_changed = true;
        }
        updated_children.push(child_next);
    }
    let (_, next_dirty, changed) =
        merkle_spine_step_kernel(0, node.local_dirty, any_child_changed, 1);
    let next_commit_id = if changed {
        let child_links: Vec<(String, String)> = updated_children
            .iter()
            .map(|c| (c.rel_path.clone(), c.commit_id.clone()))
            .collect();
        mint_commit(&node.name, &node.commit_id, &child_links)
    } else {
        node.commit_id.clone()
    };
    (
        SubmoduleMerkleNode {
            name: node.name.clone(),
            rel_path: node.rel_path.clone(),
            commit_id: next_commit_id,
            local_dirty: next_dirty,
            children: updated_children,
        },
        changed,
    )
}

/// Simplified entry kind for pure 3-way merge algebraic decision rules (Theorem T3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlgebraicEntryToken {
    /// Path is absent in this tree side.
    Absent,
    /// Regular file or executable identified by compact content token.
    File(u64),
    /// Symbolic link identified by compact target token.
    Symlink(u64),
    /// Git submodule gitlink identified by compact commit token.
    GitSubmodule(u64),
    /// Subdirectory tree identified by compact tree token.
    Tree(u64),
}

/// Algebraic 3-way merge classification before/after content-aware inner submodule merge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlgebraicMerge3<T> {
    /// Trivial or content-aware resolved entry.
    Resolved(T),
    /// Irreducible 3-way conflict preserving exact `(base, left, right)` sides.
    Conflict {
        /// Common ancestor value.
        base: T,
        /// Left branch value.
        left: T,
        /// Right branch value.
        right: T,
    },
}

/// Generic zero-allocation 3-way merge law satisfying idempotence, base-identity, commutativity, and zero data loss.
pub fn evaluate_three_way_merge<T: Clone + Eq>(
    base: &T,
    left: &T,
    right: &T,
) -> AlgebraicMerge3<T> {
    if left == right {
        AlgebraicMerge3::Resolved(left.clone())
    } else if base == left {
        AlgebraicMerge3::Resolved(right.clone())
    } else if base == right {
        AlgebraicMerge3::Resolved(left.clone())
    } else {
        AlgebraicMerge3::Conflict {
            base: base.clone(),
            left: left.clone(),
            right: right.clone(),
        }
    }
}

/// Operational errors encountered while coordinating N-level Git submodule repositories.
#[derive(Debug, Error)]
pub enum SubmoduleCoordinatorError {
    /// Formal specification or `.gitmodules` invariant violation.
    #[error(transparent)]
    Spec(#[from] SubmoduleSpecError),
    /// Jujutsu commit/tree backend failure.
    #[error(transparent)]
    Backend(#[from] BackendError),
    /// Filesystem I/O failure.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// Git command invocation failure inside an absorbed submodule store.
    #[error("Git submodule operation failed: {0}")]
    GitCommand(String),
}

/// Computes the canonical absorbed Git bare directory `<super_git_dir>/modules/<m1>/.../modules/<mN>`.
pub fn absorbed_module_git_dir(super_git_dir: &Path, module_chain: &[String]) -> PathBuf {
    let mut dir = super_git_dir.to_path_buf();
    for module_name in module_chain {
        dir.push(ABSORBED_MODULES_DIR_NAME);
        for seg in module_name.split('/') {
            dir.push(seg);
        }
    }
    dir
}

fn run_git_cmd(
    git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<String, SubmoduleCoordinatorError> {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "protocol.file.allow=always"]);
    cmd.args(["-c", "submodule.recurse=false"]);
    if let Some(gd) = git_dir {
        cmd.arg(format!("--git-dir={}", gd.display()));
    }
    if let Some(wt) = work_tree {
        cmd.arg(format!("--work-tree={}", wt.display()));
    }
    cmd.args(args);
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(SubmoduleCoordinatorError::GitCommand(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn git_commit_exists(module_git_dir: &Path, commit_hex: &str) -> bool {
    let spec = format!("{commit_hex}^{{commit}}");
    run_git_cmd(Some(module_git_dir), None, &["cat-file", "-e", &spec]).is_ok()
}

fn resolve_super_origin_url(super_git_dir: &Path, fallback_root: &Path) -> String {
    if let Ok(url) = run_git_cmd(
        Some(super_git_dir),
        None,
        &["config", "--get", "remote.origin.url"],
    ) {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    fallback_root.to_string_lossy().into_owned()
}

fn ensure_absorbed_module_commit(
    module_git_dir: &Path,
    resolved_url: &str,
    commit_hex: &str,
) -> Result<bool, SubmoduleCoordinatorError> {
    if !module_git_dir.join("HEAD").is_file() {
        fs::create_dir_all(module_git_dir)?;
        run_git_cmd(
            None,
            None,
            &["init", "--bare", &module_git_dir.to_string_lossy()],
        )?;
    }
    if run_git_cmd(
        Some(module_git_dir),
        None,
        &["config", "--get", "remote.origin.url"],
    )
    .is_ok()
    {
        drop(run_git_cmd(
            Some(module_git_dir),
            None,
            &["remote", "set-url", "origin", resolved_url],
        ));
    } else {
        drop(run_git_cmd(
            Some(module_git_dir),
            None,
            &["remote", "add", "origin", resolved_url],
        ));
    }

    if git_commit_exists(module_git_dir, commit_hex) {
        return Ok(true);
    }

    drop(run_git_cmd(
        Some(module_git_dir),
        None,
        &["fetch", "--tags", "origin"],
    ));
    if git_commit_exists(module_git_dir, commit_hex) {
        return Ok(true);
    }

    drop(run_git_cmd(
        Some(module_git_dir),
        None,
        &["fetch", "origin", commit_hex],
    ));
    Ok(git_commit_exists(module_git_dir, commit_hex))
}

fn read_gitlinks_in_git_commit(
    module_git_dir: &Path,
    commit_hex: &str,
) -> Result<BTreeMap<String, String>, SubmoduleCoordinatorError> {
    let out = run_git_cmd(
        Some(module_git_dir),
        None,
        &["ls-tree", "-r", "-z", commit_hex],
    )?;
    let mut map = BTreeMap::new();
    for entry in out.split('\0') {
        if entry.is_empty() {
            continue;
        }
        if let Some((meta, rel_path)) = entry.split_once('\t') {
            let mut parts = meta.split_whitespace();
            let mode = parts.next().unwrap_or("");
            let kind = parts.next().unwrap_or("");
            let oid = parts.next().unwrap_or("");
            if mode == "160000" && kind == "commit" && !oid.is_empty() {
                map.insert(rel_path.to_string(), oid.to_string());
            }
        }
    }
    Ok(map)
}

fn read_gitmodules_in_git_commit(
    module_git_dir: &Path,
    commit_hex: &str,
) -> Result<Option<Vec<SubmoduleConfigEntry>>, SubmoduleCoordinatorError> {
    let spec = format!("{commit_hex}:{GITMODULES_FILE_NAME}");
    let mut cmd = Command::new("git");
    cmd.arg(format!("--git-dir={}", module_git_dir.display()));
    cmd.args(["cat-file", "blob", &spec]);
    let output = cmd.output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let entries = parse_gitmodules_bytes(&output.stdout)?;
    Ok(Some(entries))
}

async fn read_top_level_submodules_from_tree(
    tree: &MergedTree,
) -> Result<Vec<(SubmoduleConfigEntry, String)>, SubmoduleCoordinatorError> {
    let gm_path =
        RepoPath::from_internal_string(GITMODULES_FILE_NAME).expect("valid .gitmodules path");
    let gm_val = tree.path_value(gm_path).await?;
    let Some(TreeValue::File { id, .. }) = gm_val.as_normal() else {
        return Ok(Vec::new());
    };
    let mut reader = tree.store().read_file(gm_path, id).await?;
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .await
        .map_err(|err| BackendError::ReadFile {
            path: gm_path.to_owned(),
            id: id.clone(),
            source: err.into(),
        })?;
    let entries = parse_gitmodules_bytes(&buf)?;
    let mut resolved = Vec::new();
    for entry in entries {
        let Ok(sub_path) = RepoPathBuf::from_internal_string(entry.path.clone()) else {
            continue;
        };
        let val = tree.path_value(&sub_path).await?;
        if let Some(TreeValue::GitSubmodule(cid)) = val.as_normal() {
            resolved.push((entry, cid.hex()));
        }
    }
    Ok(resolved)
}

fn is_submodule_worktree_clean(
    module_git_dir: &Path,
    sub_worktree: &Path,
    expected_cid: &str,
) -> bool {
    if !module_git_dir.join("HEAD").is_file() || !sub_worktree.is_dir() {
        return true;
    }
    let Ok(head_out) = run_git_cmd(Some(module_git_dir), None, &["rev-parse", "HEAD"]) else {
        return false;
    };
    if head_out.trim() != expected_cid {
        return false;
    }
    let Ok(status_out) = run_git_cmd(
        Some(module_git_dir),
        Some(sub_worktree),
        &["status", "--porcelain", "--ignore-submodules=all", "-uall"],
    ) else {
        return false;
    };
    status_out.trim().is_empty()
}

fn prune_submodule_worktree_recursive(
    super_git_dir: &Path,
    module_chain: &[String],
    sub_worktree: &Path,
    old_cid: &str,
    stop_dir: &Path,
) -> Result<(), SubmoduleCoordinatorError> {
    if !sub_worktree.exists() {
        return Ok(());
    }
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);
    if module_git_dir.join("HEAD").is_file()
        && let Ok(Some(child_entries)) = read_gitmodules_in_git_commit(&module_git_dir, old_cid)
        && let Ok(child_links) = read_gitlinks_in_git_commit(&module_git_dir, old_cid)
    {
        for child in child_entries {
            if let Some(child_cid) = child_links.get(&child.path) {
                let mut child_chain = module_chain.to_vec();
                child_chain.push(child.name);
                let child_wt = sub_worktree.join(&child.path);
                prune_submodule_worktree_recursive(
                    super_git_dir,
                    &child_chain,
                    &child_wt,
                    child_cid,
                    sub_worktree,
                )?;
            }
        }
    }

    if is_submodule_worktree_clean(&module_git_dir, sub_worktree, old_cid) {
        drop(fs::remove_dir_all(sub_worktree));
        let mut cur = sub_worktree.parent();
        while let Some(dir) = cur {
            if dir == stop_dir || fs::remove_dir(dir).is_err() {
                break;
            }
            cur = dir.parent();
        }
    }
    Ok(())
}

fn materialize_node_recursive(
    super_git_dir: &Path,
    module_chain: &[String],
    parent_url: &str,
    parent_worktree: &Path,
    entry: &SubmoduleConfigEntry,
    target_cid: &str,
    guard: &SubmoduleCycleGuard,
) -> Result<(), SubmoduleCoordinatorError> {
    let resolved_url = resolve_submodule_url(parent_url, &entry.url);
    let next_guard = guard.descend(&resolved_url, target_cid)?;
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);

    if !ensure_absorbed_module_commit(&module_git_dir, &resolved_url, target_cid)? {
        return Ok(());
    }

    let sub_worktree = parent_worktree.join(&entry.path);
    fs::create_dir_all(&sub_worktree)?;

    // If this submodule worktree was already checked out at a different commit, prune removed nested children first.
    if sub_worktree.join(".git").exists()
        && let Ok(prev_head_raw) = run_git_cmd(Some(&module_git_dir), None, &["rev-parse", "HEAD"])
    {
        let prev_head = prev_head_raw.trim();
        if prev_head != target_cid
            && let Ok(Some(old_kids)) = read_gitmodules_in_git_commit(&module_git_dir, prev_head)
            && let Ok(old_links) = read_gitlinks_in_git_commit(&module_git_dir, prev_head)
        {
            let new_kids_paths: std::collections::HashSet<String> =
                read_gitmodules_in_git_commit(&module_git_dir, target_cid)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|e| e.path)
                    .collect();
            for old_kid in old_kids {
                if !new_kids_paths.contains(&old_kid.path)
                    && let Some(old_kid_cid) = old_links.get(&old_kid.path)
                {
                    let mut child_chain = module_chain.to_vec();
                    child_chain.push(old_kid.name);
                    prune_submodule_worktree_recursive(
                        super_git_dir,
                        &child_chain,
                        &sub_worktree.join(&old_kid.path),
                        old_kid_cid,
                        &sub_worktree,
                    )?;
                }
            }
        }
    }

    let canon_wt = fs::canonicalize(&sub_worktree).unwrap_or_else(|_| sub_worktree.clone());
    let canon_gd = fs::canonicalize(&module_git_dir).unwrap_or_else(|_| module_git_dir.clone());
    let rel_gitdir = file_util::relative_path(&canon_wt, &canon_gd);
    let rel_worktree = file_util::relative_path(&canon_gd, &canon_wt);

    let gitfile_path = sub_worktree.join(".git");
    if gitfile_path.is_file() || !gitfile_path.exists() {
        fs::write(&gitfile_path, format!("gitdir: {}\n", rel_gitdir.display()))?;
        drop(run_git_cmd(
            Some(&module_git_dir),
            None,
            &["config", "core.bare", "false"],
        ));
        drop(run_git_cmd(
            Some(&module_git_dir),
            None,
            &["config", "core.worktree", &rel_worktree.to_string_lossy()],
        ));
    }

    run_git_cmd(
        Some(&module_git_dir),
        Some(&sub_worktree),
        &["checkout", "--force", "--detach", target_cid],
    )?;

    if let Some(child_entries) = read_gitmodules_in_git_commit(&module_git_dir, target_cid)? {
        let child_links = read_gitlinks_in_git_commit(&module_git_dir, target_cid)?;
        for child in child_entries {
            if let Some(child_cid) = child_links.get(&child.path) {
                let mut child_chain = module_chain.to_vec();
                child_chain.push(child.name.clone());
                materialize_node_recursive(
                    super_git_dir,
                    &child_chain,
                    &resolved_url,
                    &sub_worktree,
                    &child,
                    child_cid,
                    &next_guard,
                )?;
            }
        }
    }

    Ok(())
}

fn fetch_node_recursive(
    super_git_dir: &Path,
    module_chain: &[String],
    parent_url: &str,
    entry: &SubmoduleConfigEntry,
    target_cid: &str,
    guard: &SubmoduleCycleGuard,
) -> Result<(), SubmoduleCoordinatorError> {
    let resolved_url = resolve_submodule_url(parent_url, &entry.url);
    let next_guard = guard.descend(&resolved_url, target_cid)?;
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);
    if !ensure_absorbed_module_commit(&module_git_dir, &resolved_url, target_cid)? {
        return Ok(());
    }
    if let Some(child_entries) = read_gitmodules_in_git_commit(&module_git_dir, target_cid)? {
        let child_links = read_gitlinks_in_git_commit(&module_git_dir, target_cid)?;
        for child in child_entries {
            if let Some(child_cid) = child_links.get(&child.path) {
                let mut child_chain = module_chain.to_vec();
                child_chain.push(child.name.clone());
                fetch_node_recursive(
                    super_git_dir,
                    &child_chain,
                    &resolved_url,
                    &child,
                    child_cid,
                    &next_guard,
                )?;
            }
        }
    }
    Ok(())
}

/// Fetches N-level Git submodule commits referenced by the given superproject `commit_ids`.
pub async fn fetch_submodules_for_commits(
    store: &Arc<Store>,
    commit_ids: Vec<CommitId>,
) -> Result<(), SubmoduleCoordinatorError> {
    let Ok(git_backend) = get_git_backend(store) else {
        return Ok(());
    };
    let super_git_dir = git_backend.git_repo_path();
    let origin_url = resolve_super_origin_url(super_git_dir, super_git_dir);
    let guard = SubmoduleCycleGuard::default();

    for cid in commit_ids {
        let Ok(commit) = store.get_commit_async(&cid).await else {
            continue;
        };
        let top_subs = read_top_level_submodules_from_tree(&commit.tree()).await?;
        for (entry, sub_cid) in top_subs {
            let chain = vec![entry.name.clone()];
            fetch_node_recursive(super_git_dir, &chain, &origin_url, &entry, &sub_cid, &guard)?;
        }
    }
    Ok(())
}

/// Reconciles all N hierarchical levels of Git submodules on disk during `Workspace::check_out`
/// (including `jj git clone`, `jj new`, `jj edit`, and `jj op restore`).
pub async fn reconcile_workspace_submodules(
    store: &Arc<Store>,
    workspace_root: &Path,
    old_tree: Option<&MergedTree>,
    new_tree: &MergedTree,
) -> Result<(), SubmoduleCoordinatorError> {
    let Ok(git_backend) = get_git_backend(store) else {
        return Ok(());
    };
    let super_git_dir = git_backend.git_repo_path();
    let super_origin = resolve_super_origin_url(super_git_dir, workspace_root);

    let old_subs = match old_tree {
        Some(prev) => read_top_level_submodules_from_tree(prev)
            .await
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let new_subs = read_top_level_submodules_from_tree(new_tree).await?;

    let new_paths: std::collections::HashSet<&str> =
        new_subs.iter().map(|(e, _)| e.path.as_str()).collect();

    // Bottom-up pruning of submodules removed between `old_tree` and `new_tree` (Theorem T4).
    for (old_entry, old_cid) in &old_subs {
        if !new_paths.contains(old_entry.path.as_str()) {
            let chain = vec![old_entry.name.clone()];
            let sub_wt = workspace_root.join(&old_entry.path);
            prune_submodule_worktree_recursive(
                super_git_dir,
                &chain,
                &sub_wt,
                old_cid,
                workspace_root,
            )?;
        }
    }

    // Top-down N-level recursive materialization of active submodules.
    let guard = SubmoduleCycleGuard::default();
    for (entry, target_cid) in &new_subs {
        let chain = vec![entry.name.clone()];
        materialize_node_recursive(
            super_git_dir,
            &chain,
            &super_origin,
            workspace_root,
            entry,
            target_cid,
            &guard,
        )?;
    }

    Ok(())
}

fn mint_git_commit_in_module(
    module_git_dir: &Path,
    tree_oid: &str,
    parents: &[&str],
    message: &str,
) -> Result<String, SubmoduleCoordinatorError> {
    let mut cmd = Command::new("git");
    cmd.arg(format!("--git-dir={}", module_git_dir.display()));
    cmd.env("GIT_AUTHOR_NAME", "Jujutsu Submodule Coordinator");
    cmd.env("GIT_AUTHOR_EMAIL", "jj@localhost");
    cmd.env("GIT_COMMITTER_NAME", "Jujutsu Submodule Coordinator");
    cmd.env("GIT_COMMITTER_EMAIL", "jj@localhost");
    cmd.arg("commit-tree").arg(tree_oid);
    for p in parents {
        cmd.arg("-p").arg(p);
    }
    cmd.arg("-m").arg(message);
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(SubmoduleCoordinatorError::GitCommand(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn snapshot_node_bottom_up(
    super_git_dir: &Path,
    module_chain: &[String],
    sub_worktree: &Path,
    expected_cid: &str,
    guard: &SubmoduleCycleGuard,
) -> Result<String, SubmoduleCoordinatorError> {
    let module_key = module_chain.join("/");
    let next_guard = guard.descend(&module_key, expected_cid)?;
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);
    if !module_git_dir.join("HEAD").is_file() || !sub_worktree.join(".git").exists() {
        return Ok(expected_cid.to_string());
    }

    let current_head = run_git_cmd(Some(&module_git_dir), None, &["rev-parse", "HEAD"])?
        .trim()
        .to_string();

    // 1. Post-order recursion across child submodules at depth `k + 1 .. N`
    let child_entries = if sub_worktree.join(GITMODULES_FILE_NAME).is_file() {
        let raw = fs::read(sub_worktree.join(GITMODULES_FILE_NAME))?;
        parse_gitmodules_bytes(&raw)?
    } else {
        read_gitmodules_in_git_commit(&module_git_dir, &current_head)?.unwrap_or_default()
    };
    let old_child_links = read_gitlinks_in_git_commit(&module_git_dir, &current_head)?;
    let mut updated_child_links: Vec<(String, String)> = Vec::new();
    let mut any_child_changed = false;

    for child in &child_entries {
        if let Some(old_child_cid) = old_child_links.get(&child.path) {
            let mut child_chain = module_chain.to_vec();
            child_chain.push(child.name.clone());
            let child_wt = sub_worktree.join(&child.path);
            let new_child_cid = snapshot_node_bottom_up(
                super_git_dir,
                &child_chain,
                &child_wt,
                old_child_cid,
                &next_guard,
            )?;
            if &new_child_cid != old_child_cid {
                any_child_changed = true;
            }
            updated_child_links.push((child.path.clone(), new_child_cid));
        }
    }

    // 2. Local cleanliness check excluding child submodules (`--ignore-submodules=all`)
    let status_out = run_git_cmd(
        Some(&module_git_dir),
        Some(sub_worktree),
        &["status", "--porcelain", "--ignore-submodules=all", "-uall"],
    )?;
    let local_dirty = !status_out.trim().is_empty();
    let (_, _, should_mint) = merkle_spine_step_kernel(0, local_dirty, any_child_changed, 1);

    if !should_mint {
        // Theorem T2 Frame Isolation: zero phantom commits on clean subtrees!
        return Ok(current_head);
    }

    if local_dirty {
        run_git_cmd(Some(&module_git_dir), Some(sub_worktree), &["add", "-A"])?;
    }
    for (child_rel_path, child_cid) in &updated_child_links {
        let cacheinfo = format!("160000,{child_cid},{child_rel_path}");
        run_git_cmd(
            Some(&module_git_dir),
            Some(sub_worktree),
            &["update-index", "--cacheinfo", &cacheinfo],
        )?;
    }

    let new_tree_oid = run_git_cmd(Some(&module_git_dir), Some(sub_worktree), &["write-tree"])?
        .trim()
        .to_string();
    let head_tree_oid = run_git_cmd(
        Some(&module_git_dir),
        None,
        &["rev-parse", &format!("{current_head}^{{tree}}")],
    )?
    .trim()
    .to_string();

    if new_tree_oid == head_tree_oid {
        return Ok(current_head);
    }

    let new_cid = mint_git_commit_in_module(
        &module_git_dir,
        &new_tree_oid,
        &[&current_head],
        "jj: snapshot submodule working copy",
    )?;
    run_git_cmd(
        Some(&module_git_dir),
        None,
        &["update-ref", "--no-deref", "HEAD", &new_cid],
    )?;
    Ok(new_cid)
}

/// Snapshots all N levels of Git submodules bottom-up (Theorem T2) and bubbles updated
/// [`TreeValue::GitSubmodule`] commit IDs into the superproject [`MergedTree`].
pub async fn snapshot_working_copy_submodules(
    store: &Arc<Store>,
    workspace_root: &Path,
    current_tree: &MergedTree,
) -> Result<(MergedTree, bool), SubmoduleCoordinatorError> {
    let Ok(git_backend) = get_git_backend(store) else {
        return Ok((current_tree.clone(), false));
    };
    let top_subs = read_top_level_submodules_from_tree(current_tree).await?;
    if top_subs.is_empty() {
        return Ok((current_tree.clone(), false));
    }

    let super_git_dir = git_backend.git_repo_path();
    let guard = SubmoduleCycleGuard::default();
    let mut builder = MergedTreeBuilder::new(current_tree.clone());
    let mut any_top_changed = false;

    for (entry, old_cid) in top_subs {
        let chain = vec![entry.name.clone()];
        let sub_wt = workspace_root.join(&entry.path);
        let new_cid = snapshot_node_bottom_up(super_git_dir, &chain, &sub_wt, &old_cid, &guard)?;
        if new_cid != old_cid {
            let repo_path =
                RepoPathBuf::from_internal_string(entry.path).expect("validated submodule path");
            builder.set_or_remove(
                repo_path,
                Some(TreeValue::GitSubmodule(
                    CommitId::try_from_hex(&new_cid).expect("valid git commit hex"),
                )),
            );
            any_top_changed = true;
        }
    }

    if any_top_changed {
        let next_tree = builder.write_tree().await?;
        Ok((next_tree, true))
    } else {
        Ok((current_tree.clone(), false))
    }
}

fn rewrite_git_commit_with_child_gitlinks(
    module_git_dir: &Path,
    source_cid: &str,
    overrides: &[(String, String)],
) -> Result<String, SubmoduleCoordinatorError> {
    if overrides.is_empty() {
        return Ok(source_cid.to_string());
    }
    let tmp_idx_dir = tempfile::Builder::new().prefix("jj-sub-idx-").tempdir()?;
    let idx_path = tmp_idx_dir.path().join("index");

    let run_with_idx = |args: &[&str]| -> Result<String, SubmoduleCoordinatorError> {
        let mut cmd = Command::new("git");
        cmd.arg(format!("--git-dir={}", module_git_dir.display()));
        cmd.env("GIT_INDEX_FILE", &idx_path);
        cmd.args(args);
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(SubmoduleCoordinatorError::GitCommand(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };

    drop(run_with_idx(&["read-tree", source_cid])?);
    for (rel_path, new_cid) in overrides {
        let info = format!("160000,{new_cid},{rel_path}");
        drop(run_with_idx(&["update-index", "--cacheinfo", &info])?);
    }
    let patched_tree = run_with_idx(&["write-tree"])?;
    mint_git_commit_in_module(
        module_git_dir,
        &patched_tree,
        &[source_cid],
        "jj: temporary child gitlink projection",
    )
}

fn try_merge_submodule_commits_recursive(
    super_git_dir: &Path,
    module_chain: &[String],
    base_cid: Option<&str>,
    left_cid: &str,
    right_cid: &str,
    guard: &SubmoduleCycleGuard,
) -> Result<Option<String>, SubmoduleCoordinatorError> {
    let module_key = module_chain.join("/");
    let next_guard = guard.descend(&module_key, left_cid)?;
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);
    if !module_git_dir.join("HEAD").is_file()
        || !git_commit_exists(&module_git_dir, left_cid)
        || !git_commit_exists(&module_git_dir, right_cid)
    {
        return Ok(None);
    }

    // 1. Recursively resolve divergent child submodule gitlinks at depth `k + 1 .. N` first!
    let left_children =
        read_gitmodules_in_git_commit(&module_git_dir, left_cid)?.unwrap_or_default();
    let base_links = match base_cid {
        Some(b) if git_commit_exists(&module_git_dir, b) => {
            read_gitlinks_in_git_commit(&module_git_dir, b)?
        }
        _ => BTreeMap::new(),
    };
    let left_links = read_gitlinks_in_git_commit(&module_git_dir, left_cid)?;
    let right_links = read_gitlinks_in_git_commit(&module_git_dir, right_cid)?;

    let mut child_overrides: Vec<(String, String)> = Vec::new();
    for child in &left_children {
        if let (Some(l_child), Some(r_child)) =
            (left_links.get(&child.path), right_links.get(&child.path))
        {
            let b_child = base_links.get(&child.path).map(String::as_str);
            if l_child != r_child
                && Some(l_child.as_str()) != b_child
                && Some(r_child.as_str()) != b_child
            {
                let mut child_chain = module_chain.to_vec();
                child_chain.push(child.name.clone());
                let Some(merged_child) = try_merge_submodule_commits_recursive(
                    super_git_dir,
                    &child_chain,
                    b_child,
                    l_child,
                    r_child,
                    &next_guard,
                )?
                else {
                    return Ok(None);
                };
                child_overrides.push((child.path.clone(), merged_child));
            }
        }
    }

    let eff_left =
        rewrite_git_commit_with_child_gitlinks(&module_git_dir, left_cid, &child_overrides)?;
    let eff_right =
        rewrite_git_commit_with_child_gitlinks(&module_git_dir, right_cid, &child_overrides)?;

    // 2. Content-aware 3-way merge of files & trees via `git merge-tree --write-tree`
    let mut cmd = Command::new("git");
    cmd.arg(format!("--git-dir={}", module_git_dir.display()));
    cmd.args(["merge-tree", "--write-tree"]);
    if base_cid.is_none() {
        cmd.arg("--allow-unrelated-histories");
    }
    cmd.arg(&eff_left).arg(&eff_right);
    let output = cmd.output()?;
    if !output.status.success() {
        // Irreducible file/tree conflict inside submodule -> lift to first-class Jujutsu conflict!
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some(merged_tree_oid) = stdout.lines().next().map(str::trim) else {
        return Ok(None);
    };
    if merged_tree_oid.is_empty() {
        return Ok(None);
    }

    let merged_commit_oid = mint_git_commit_in_module(
        &module_git_dir,
        merged_tree_oid,
        &[left_cid, right_cid],
        "jj: content-aware submodule merge",
    )?;
    Ok(Some(merged_commit_oid))
}

async fn collect_known_submodule_names(
    merged: &MergedTree,
    commits: &[Commit],
) -> BTreeMap<String, String> {
    let mut path_to_name = BTreeMap::new();
    let gm_path = RepoPath::from_internal_string(GITMODULES_FILE_NAME).expect("valid path");

    let mut candidate_trees = vec![merged.clone()];
    for c in commits {
        candidate_trees.push(c.tree());
    }
    for tree in candidate_trees {
        if let Ok(val) = tree.path_value(gm_path).await
            && let Some(TreeValue::File { id, .. }) = val.as_normal()
            && let Ok(mut reader) = tree.store().read_file(gm_path, id).await
        {
            let mut buf = Vec::new();
            if reader.read_to_end(&mut buf).await.is_ok()
                && let Ok(entries) = parse_gitmodules_bytes(&buf)
            {
                for entry in entries {
                    path_to_name.entry(entry.path).or_insert(entry.name);
                }
            }
        }
    }
    path_to_name
}

/// Resolves 3-way [`TreeValue::GitSubmodule`] conflicts in `merged` via recursive N-level
/// content-aware tree merging while preserving irreducible or heterogeneous first-class conflicts (Theorem T3).
pub async fn resolve_submodule_conflicts_in_tree(
    store: &Arc<Store>,
    commits: &[Commit],
    merged: MergedTree,
) -> BackendResult<MergedTree> {
    if !merged.has_conflict() {
        return Ok(merged);
    }
    let Ok(git_backend) = get_git_backend(store) else {
        return Ok(merged);
    };
    let path_to_name = collect_known_submodule_names(&merged, commits).await;
    if path_to_name.is_empty() {
        return Ok(merged);
    }

    let super_git_dir = git_backend.git_repo_path();
    let guard = SubmoduleCycleGuard::default();
    let conflicts: Vec<_> = futures::StreamExt::collect(merged.conflicts()).await;
    let mut builder = MergedTreeBuilder::new(merged.clone());
    let mut resolved_any = false;

    for (repo_path, conflict_res) in conflicts {
        let conflict = conflict_res?.simplify();
        let removes: Vec<_> = conflict.removes().collect();
        let adds: Vec<_> = conflict.adds().collect();
        if removes.len() != 1 || adds.len() != 2 {
            continue;
        }
        let (Some(TreeValue::GitSubmodule(left_id)), Some(TreeValue::GitSubmodule(right_id))) =
            (adds[0].as_ref(), adds[1].as_ref())
        else {
            // Heterogeneous conflict (e.g. File <-> GitSubmodule): preserve first-class conflict!
            continue;
        };
        let base_hex = match removes[0].as_ref() {
            Some(TreeValue::GitSubmodule(b_id)) => Some(b_id.hex()),
            None => None,
            Some(_) => continue,
        };
        let Some(module_name) = path_to_name.get(repo_path.as_internal_file_string()) else {
            continue;
        };
        let chain = vec![module_name.clone()];
        if let Ok(Some(merged_hex)) = try_merge_submodule_commits_recursive(
            super_git_dir,
            &chain,
            base_hex.as_deref(),
            &left_id.hex(),
            &right_id.hex(),
            &guard,
        ) {
            builder.set_or_remove(
                repo_path,
                Some(TreeValue::GitSubmodule(
                    CommitId::try_from_hex(&merged_hex).expect("valid git commit hex"),
                )),
            );
            resolved_any = true;
        }
    }

    if resolved_any {
        builder.write_tree().await
    } else {
        Ok(merged)
    }
}
