use std::fs;
use std::path::Path;
use std::process::Command;

use crate::emit_jj_tests;
use crate::emit_pure_core::render_pure_core;
use crate::spec_ir::SpecIr;

pub fn emit_jj_slice(spec: &SpecIr, jj_root: &Path, slice: u8) -> Result<(), String> {
    if !(1..=3).contains(&slice) {
        return Err(format!("unsupported slice {slice}, expected 1, 2, or 3"));
    }

    // 1. Emit `lib/src/git_submodules.rs` (Pure Verified Core + Phase 1..=slice Coordinator)
    let git_submodules_rs = render_git_submodules_module(spec, slice);
    write_file(&jj_root.join("lib/src/git_submodules.rs"), &git_submodules_rs)?;

    // 2. Emit `lib/src/submodule_store.rs` and `lib/src/default_submodule_store.rs`
    write_file(
        &jj_root.join("lib/src/submodule_store.rs"),
        &render_submodule_store_rs(spec),
    )?;
    write_file(
        &jj_root.join("lib/src/default_submodule_store.rs"),
        &render_default_submodule_store_rs(),
    )?;

    // 3. Declarative port wiring for Phase 1 (`lib.rs`, `workspace.rs`, `local_working_copy.rs`, `fetch.rs`, `test_working_copy.rs`, `lib/tests/runner.rs`)
    patch_once(
        &jj_root.join("lib/src/lib.rs"),
        "#[cfg(feature = \"git\")]\npub mod git;\n",
        "#[cfg(feature = \"git\")]\npub mod git;\n#[cfg(feature = \"git\")]\npub mod git_submodules;\n",
        "pub mod git_submodules;",
    )?;

    patch_once(
        &jj_root.join("lib/src/workspace.rs"),
        "        let stats = locked_ws.locked_wc().check_out(commit).await?;\n",
        "        let stats = locked_ws.locked_wc().check_out(commit).await?;\n        #[cfg(feature = \"git\")]\n        crate::git_submodules::reconcile_workspace_submodules(\n            locked_ws.base.repo_loader().store(),\n            locked_ws.base.workspace_root(),\n            old_tree,\n            &commit.tree(),\n        )\n        .await\n        .map_err(|err| CheckoutError::Other {\n            message: \"Failed to materialize Git submodules\".to_string(),\n            err: err.into(),\n        })?;\n",
        "reconcile_workspace_submodules(",
    )?;

    // Remove obsolete `ignoring git submodule` stderr noise in `local_working_copy.rs` and update the single legacy snapshot
    let lwc_path = jj_root.join("local-working-copy/src/local_working_copy.rs");
    let lwc_src = fs::read_to_string(&lwc_path).map_err(|e| e.to_string())?;
    let lwc_patched = lwc_src
        .replace(
            "                eprintln!(\"ignoring git submodule at {path:?}\");\n",
            "",
        )
        .replace(
            "                    eprintln!(\"ignoring git submodule at {path:?}\");\n",
            "",
        )
        .replace(
            "                        TreeValue::GitSubmodule(_id) => {\n                            eprintln!(\"ignoring git submodule at {path:?}\");\n                            FileType::GitSubmodule\n                        }\n",
            "                        TreeValue::GitSubmodule(_id) => FileType::GitSubmodule,\n",
        );
    write_file(&lwc_path, &lwc_patched)?;

    let cli_wc_test = jj_root.join("cli/tests/test_working_copy.rs");
    let cli_wc_src = fs::read_to_string(&cli_wc_test).map_err(|e| e.to_string())?;
    let cli_wc_patched =
        cli_wc_src.replace("    ignoring git submodule at \"sub\"\n", "");
    write_file(&cli_wc_test, &cli_wc_patched)?;

    patch_once(
        &jj_root.join("cli/src/commands/git/fetch.rs"),
        "    let import_stats = git_fetch.import_refs().await?;\n",
        "    let import_stats = git_fetch.import_refs().await?;\n    jj_lib::git_submodules::fetch_submodules_for_commits(\n        tx.repo().store(),\n        tx.repo().view().heads().iter().cloned().collect(),\n    )\n    .await\n    .map_err(|err| user_error(format!(\"Failed to fetch Git submodules: {err}\")))?;\n",
        "fetch_submodules_for_commits(",
    )?;

    patch_once(
        &jj_root.join("lib/tests/runner.rs"),
        "mod test_git;\n",
        "mod test_git;\nmod test_git_submodules;\n",
        "mod test_git_submodules;",
    )?;
    write_file(
        &jj_root.join("lib/tests/test_git_submodules.rs"),
        &emit_jj_tests::render_lib_tests(slice),
    )?;

    // 4. Slice >= 2: Lazy Bottom-Up N-Level Merkle Snapshotting hook in `frontend/src/runner.rs` + CLI tests
    if slice >= 2 {
        patch_once(
            &jj_root.join("frontend/src/runner.rs"),
            "        // Compare working-copy tree and operation with repo's, and reload as needed.\n        let mut locked_ws = self.workspace.start_working_copy_mutation().await?;\n",
            "        // Compare working-copy tree and operation with repo's, and reload as needed.\n        #[cfg(feature = \"git\")]\n        let workspace_root = self.workspace.workspace_root().to_path_buf();\n        let mut locked_ws = self.workspace.start_working_copy_mutation().await?;\n",
            "let workspace_root = self.workspace.workspace_root().to_path_buf();",
        )?;
        patch_once(
            &jj_root.join("frontend/src/runner.rs"),
            "        let (new_tree, stats) = {\n            let mut options = options;\n            let progress = event_handler.snapshot_progress();\n            options.progress = progress.as_deref();\n            locked_ws.locked_wc().snapshot(&options).await?\n        };\n",
            "        let (new_tree, stats) = {\n            let mut options = options;\n            let progress = event_handler.snapshot_progress();\n            options.progress = progress.as_deref();\n            locked_ws.locked_wc().snapshot(&options).await?\n        };\n        #[cfg(feature = \"git\")]\n        let (new_tree, submodules_changed) = jj_lib::git_submodules::snapshot_working_copy_submodules(\n            self.user_repo.repo().store(),\n            &workspace_root,\n            &new_tree,\n        )\n        .await\n        .map_err(|err| {\n            RunnerError::from(jj_lib::working_copy::SnapshotError::Other {\n                message: \"Failed to snapshot Git submodules\".to_string(),\n                err: err.into(),\n            })\n        })?;\n",
            "snapshot_working_copy_submodules(",
        )?;

        patch_once(
            &jj_root.join("frontend/src/runner.rs"),
            "            mut_repo.set_wc_commit(workspace_name.clone(), new_wc_commit.id().clone())?;\n",
            "            mut_repo.set_wc_commit(workspace_name.clone(), new_wc_commit.id().clone())?;\n            #[cfg(feature = \"git\")]\n            if submodules_changed {\n                locked_ws\n                    .locked_wc()\n                    .reset(&new_wc_commit)\n                    .await\n                    .map_err(|err| {\n                        RunnerError::from(jj_lib::working_copy::SnapshotError::Other {\n                            message: \"Failed to sync working-copy tree after submodule snapshot\"\n                                .to_string(),\n                            err: err.into(),\n                        })\n                    })?;\n            }\n",
            "if submodules_changed {",
        )?;

        patch_once(
            &jj_root.join("cli/tests/runner.rs"),
            "mod test_git_root;\n",
            "mod test_git_root;\nmod test_git_submodules_cli;\n",
            "mod test_git_submodules_cli;",
        )?;
        write_file(
            &jj_root.join("cli/tests/test_git_submodules_cli.rs"),
            &emit_jj_tests::render_cli_tests(slice),
        )?;
    }

    // 5. Slice >= 3: Recursive N-Level Content-Aware 3-Way Merge hook in `lib/src/rewrite.rs`
    if slice >= 3 {
        patch_once(
            &jj_root.join("lib/src/rewrite.rs"),
            "pub async fn merge_commit_trees(repo: &dyn Repo, commits: &[Commit]) -> BackendResult<MergedTree> {\n    jj_core::commit::merge_commit_trees(repo.store(), repo.index(), commits).await\n}\n",
            "pub async fn merge_commit_trees(repo: &dyn Repo, commits: &[Commit]) -> BackendResult<MergedTree> {\n    let merged = jj_core::commit::merge_commit_trees(repo.store(), repo.index(), commits).await?;\n    #[cfg(feature = \"git\")]\n    let merged = crate::git_submodules::resolve_submodule_conflicts_in_tree(\n        repo.store(),\n        commits,\n        merged,\n    )\n    .await?;\n    Ok(merged)\n}\n",
            "resolve_submodule_conflicts_in_tree(",
        )?;
    }

    // Format emitted Rust files deterministically with `cargo +nightly fmt` if available in PATH
    let fmt_status = Command::new("cargo")
        .current_dir(jj_root)
        .args(["+nightly", "fmt", "--all"])
        .status();
    if let Ok(st) = fmt_status {
        if !st.success() {
            return Err("cargo +nightly fmt failed on generated code".to_string());
        }
    }

    Ok(())
}

fn write_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, content).map_err(|e| format!("failed to write {}: {e}", path.display()))
}

fn patch_once(path: &Path, anchor: &str, replacement: &str, idempotence_marker: &str) -> Result<(), String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if content.contains(idempotence_marker) {
        return Ok(());
    }
    if !content.contains(anchor) {
        return Err(format!(
            "port anchor not found in {}:\nexpected:\n{}",
            path.display(),
            anchor
        ));
    }
    let updated = content.replacen(anchor, replacement, 1);
    write_file(path, &updated)
}

fn render_submodule_store_rs(spec: &SpecIr) -> String {
    format!(
        r#"// Copyright 2023-2026 The Jujutsu Authors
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

//! Interface for storing submodule data.

use std::fmt::Debug;
use std::path::Path;
use std::path::PathBuf;

/// Storage for submodule data.
pub trait SubmoduleStore: Send + Sync + Debug {{
    /// Returns the name of this submodule store implementation.
    fn name(&self) -> &str;

    /// Returns the absorbed bare Git repository path for an N-level `module_chain`
    /// rooted under `super_git_dir` (e.g. `<super_git_dir>/{modules_dir}/<m1>/{modules_dir}/<m2>`).
    fn absorbed_git_module_dir(&self, super_git_dir: &Path, module_chain: &[String]) -> PathBuf {{
        let mut dir = super_git_dir.to_path_buf();
        for module_name in module_chain {{
            dir.push("{modules_dir}");
            for seg in module_name.split('/') {{
                dir.push(seg);
            }}
        }}
        dir
    }}
}}
"#,
        modules_dir = spec.absorbed_modules_dir,
    )
}

fn render_default_submodule_store_rs() -> String {
    String::from(
        r#"// Copyright 2023-2026 The Jujutsu Authors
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

//! Default implementation of [`SubmoduleStore`].

use std::path::Path;
use std::path::PathBuf;

use crate::submodule_store::SubmoduleStore;

/// Default [`SubmoduleStore`] implementation backed by absorbed Git bare module stores.
#[derive(Debug)]
pub struct DefaultSubmoduleStore {
    path: PathBuf,
}

impl DefaultSubmoduleStore {
    /// Name of this submodule store type.
    pub const NAME: &str = "default";

    /// Load an existing `SubmoduleStore`.
    pub fn load(store_path: &Path) -> Self {
        Self {
            path: store_path.to_path_buf(),
        }
    }

    /// Initializes a new submodule store at `store_path`.
    pub fn init(store_path: &Path) -> Self {
        Self {
            path: store_path.to_path_buf(),
        }
    }

    /// Returns the root metadata path of this submodule store.
    pub fn store_path(&self) -> &Path {
        &self.path
    }
}

impl SubmoduleStore for DefaultSubmoduleStore {
    fn name(&self) -> &str {
        Self::NAME
    }
}
"#,
    )
}

fn render_git_submodules_module(spec: &SpecIr, slice: u8) -> String {
    let mut core = render_pure_core(spec);
    // Upgrade `SubmoduleCycleGuard::descend` so ANY repeated `module_key` on the same ancestor spine
    // (even across differing commits `A@c1 -> B@c2 -> A@c3`) is rejected immediately as a cycle.
    core = core.replace(
        ".any(|(m, c)| m == module_key && c == commit_id)",
        ".any(|(m, _)| m == module_key)",
    );

    let mut slice_imports = String::new();
    if slice >= 2 {
        slice_imports.push_str("\nuse jj_core::merged_tree_builder::MergedTreeBuilder;");
    }
    if slice >= 3 {
        slice_imports.push_str("\nuse jj_core::backend::BackendResult;\nuse jj_core::commit::Commit;");
    }

    let mut code = format!(
        r#"// Copyright 2026 The Jujutsu Authors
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
use jj_core::backend::CommitId;
use jj_core::backend::TreeValue;
use jj_core::merged_tree::MergedTree;{slice_imports}
use jj_core::object_id::ObjectId as _;
use jj_core::repo_path::RepoPath;
use jj_core::repo_path::RepoPathBuf;
use jj_core::store::Store;
use jj_local_util::file_util;
use thiserror::Error;

use crate::git::get_git_backend;

{core}

/// Operational errors encountered while coordinating N-level Git submodule repositories.
#[derive(Debug, Error)]
pub enum SubmoduleCoordinatorError {{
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
    #[error("Git submodule operation failed: {{0}}")]
    GitCommand(String),
}}

/// Computes the canonical absorbed Git bare directory `<super_git_dir>/modules/<m1>/.../modules/<mN>`.
pub fn absorbed_module_git_dir(super_git_dir: &Path, module_chain: &[String]) -> PathBuf {{
    let mut dir = super_git_dir.to_path_buf();
    for module_name in module_chain {{
        dir.push(ABSORBED_MODULES_DIR_NAME);
        for seg in module_name.split('/') {{
            dir.push(seg);
        }}
    }}
    dir
}}

fn run_git_cmd(
    git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<String, SubmoduleCoordinatorError> {{
    let mut cmd = Command::new("git");
    cmd.args(["-c", "protocol.file.allow=always"]);
    cmd.args(["-c", "submodule.recurse=false"]);
    if let Some(gd) = git_dir {{
        cmd.arg(format!("--git-dir={{}}", gd.display()));
    }}
    if let Some(wt) = work_tree {{
        cmd.arg(format!("--work-tree={{}}", wt.display()));
    }}
    cmd.args(args);
    let output = cmd.output()?;
    if !output.status.success() {{
        return Err(SubmoduleCoordinatorError::GitCommand(format!(
            "git {{args:?}} failed: {{}}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }}
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}}

fn git_commit_exists(module_git_dir: &Path, commit_hex: &str) -> bool {{
    let spec = format!("{{commit_hex}}^{{{{commit}}}}");
    run_git_cmd(Some(module_git_dir), None, &["cat-file", "-e", &spec]).is_ok()
}}

fn resolve_super_origin_url(super_git_dir: &Path, fallback_root: &Path) -> String {{
    if let Ok(url) = run_git_cmd(Some(super_git_dir), None, &["config", "--get", "remote.origin.url"]) {{
        let trimmed = url.trim();
        if !trimmed.is_empty() {{
            return trimmed.to_string();
        }}
    }}
    fallback_root.to_string_lossy().into_owned()
}}

fn ensure_absorbed_module_commit(
    module_git_dir: &Path,
    resolved_url: &str,
    commit_hex: &str,
) -> Result<bool, SubmoduleCoordinatorError> {{
    if !module_git_dir.join("HEAD").is_file() {{
        fs::create_dir_all(module_git_dir)?;
        run_git_cmd(None, None, &["init", "--bare", &module_git_dir.to_string_lossy()])?;
    }}
    if run_git_cmd(Some(module_git_dir), None, &["config", "--get", "remote.origin.url"]).is_ok() {{
        drop(run_git_cmd(
            Some(module_git_dir),
            None,
            &["remote", "set-url", "origin", resolved_url],
        ));
    }} else {{
        drop(run_git_cmd(
            Some(module_git_dir),
            None,
            &["remote", "add", "origin", resolved_url],
        ));
    }}

    if git_commit_exists(module_git_dir, commit_hex) {{
        return Ok(true);
    }}

    drop(run_git_cmd(Some(module_git_dir), None, &["fetch", "--tags", "origin"]));
    if git_commit_exists(module_git_dir, commit_hex) {{
        return Ok(true);
    }}

    drop(run_git_cmd(Some(module_git_dir), None, &["fetch", "origin", commit_hex]));
    Ok(git_commit_exists(module_git_dir, commit_hex))
}}

fn read_gitlinks_in_git_commit(
    module_git_dir: &Path,
    commit_hex: &str,
) -> Result<BTreeMap<String, String>, SubmoduleCoordinatorError> {{
    let out = run_git_cmd(Some(module_git_dir), None, &["ls-tree", "-r", "-z", commit_hex])?;
    let mut map = BTreeMap::new();
    for entry in out.split('\0') {{
        if entry.is_empty() {{
            continue;
        }}
        if let Some((meta, rel_path)) = entry.split_once('\t') {{
            let mut parts = meta.split_whitespace();
            let mode = parts.next().unwrap_or("");
            let kind = parts.next().unwrap_or("");
            let oid = parts.next().unwrap_or("");
            if mode == "160000" && kind == "commit" && !oid.is_empty() {{
                map.insert(rel_path.to_string(), oid.to_string());
            }}
        }}
    }}
    Ok(map)
}}

fn read_gitmodules_in_git_commit(
    module_git_dir: &Path,
    commit_hex: &str,
) -> Result<Option<Vec<SubmoduleConfigEntry>>, SubmoduleCoordinatorError> {{
    let spec = format!("{{commit_hex}}:{{GITMODULES_FILE_NAME}}");
    let mut cmd = Command::new("git");
    cmd.arg(format!("--git-dir={{}}", module_git_dir.display()));
    cmd.args(["cat-file", "blob", &spec]);
    let output = cmd.output()?;
    if !output.status.success() {{
        return Ok(None);
    }}
    let entries = parse_gitmodules_bytes(&output.stdout)?;
    Ok(Some(entries))
}}

async fn read_top_level_submodules_from_tree(
    tree: &MergedTree,
) -> Result<Vec<(SubmoduleConfigEntry, String)>, SubmoduleCoordinatorError> {{
    let gm_path = RepoPath::from_internal_string(GITMODULES_FILE_NAME).expect("valid .gitmodules path");
    let gm_val = tree.path_value(gm_path).await?;
    let Some(TreeValue::File {{ id, .. }}) = gm_val.as_normal() else {{
        return Ok(Vec::new());
    }};
    let mut reader = tree.store().read_file(gm_path, id).await?;
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .await
        .map_err(|err| BackendError::ReadFile {{
            path: gm_path.to_owned(),
            id: id.clone(),
            source: err.into(),
        }})?;
    let entries = parse_gitmodules_bytes(&buf)?;
    let mut resolved = Vec::new();
    for entry in entries {{
        let Ok(sub_path) = RepoPathBuf::from_internal_string(entry.path.clone()) else {{
            continue;
        }};
        let val = tree.path_value(&sub_path).await?;
        if let Some(TreeValue::GitSubmodule(cid)) = val.as_normal() {{
            resolved.push((entry, cid.hex()));
        }}
    }}
    Ok(resolved)
}}

fn is_submodule_worktree_clean(
    module_git_dir: &Path,
    sub_worktree: &Path,
    expected_cid: &str,
) -> bool {{
    if !module_git_dir.join("HEAD").is_file() || !sub_worktree.is_dir() {{
        return true;
    }}
    let Ok(head_out) = run_git_cmd(Some(module_git_dir), None, &["rev-parse", "HEAD"]) else {{
        return false;
    }};
    if head_out.trim() != expected_cid {{
        return false;
    }}
    let Ok(status_out) = run_git_cmd(
        Some(module_git_dir),
        Some(sub_worktree),
        &["status", "--porcelain", "--ignore-submodules=all", "-uall"],
    ) else {{
        return false;
    }};
    status_out.trim().is_empty()
}}

fn prune_submodule_worktree_recursive(
    super_git_dir: &Path,
    module_chain: &[String],
    sub_worktree: &Path,
    old_cid: &str,
    stop_dir: &Path,
) -> Result<(), SubmoduleCoordinatorError> {{
    if !sub_worktree.exists() {{
        return Ok(());
    }}
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);
    if module_git_dir.join("HEAD").is_file()
        && let Ok(Some(child_entries)) = read_gitmodules_in_git_commit(&module_git_dir, old_cid)
        && let Ok(child_links) = read_gitlinks_in_git_commit(&module_git_dir, old_cid)
    {{
        for child in child_entries {{
            if let Some(child_cid) = child_links.get(&child.path) {{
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
            }}
        }}
    }}

    if is_submodule_worktree_clean(&module_git_dir, sub_worktree, old_cid) {{
        drop(fs::remove_dir_all(sub_worktree));
        let mut cur = sub_worktree.parent();
        while let Some(dir) = cur {{
            if dir == stop_dir || fs::remove_dir(dir).is_err() {{
                break;
            }}
            cur = dir.parent();
        }}
    }}
    Ok(())
}}

fn materialize_node_recursive(
    super_git_dir: &Path,
    module_chain: &[String],
    parent_url: &str,
    parent_worktree: &Path,
    entry: &SubmoduleConfigEntry,
    target_cid: &str,
    guard: &SubmoduleCycleGuard,
) -> Result<(), SubmoduleCoordinatorError> {{
    let resolved_url = resolve_submodule_url(parent_url, &entry.url);
    let next_guard = guard.descend(&resolved_url, target_cid)?;
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);

    if !ensure_absorbed_module_commit(&module_git_dir, &resolved_url, target_cid)? {{
        return Ok(());
    }}

    let sub_worktree = parent_worktree.join(&entry.path);
    fs::create_dir_all(&sub_worktree)?;

    // If this submodule worktree was already checked out at a different commit, prune removed nested children first.
    if sub_worktree.join(".git").exists()
        && let Ok(prev_head_raw) = run_git_cmd(Some(&module_git_dir), None, &["rev-parse", "HEAD"])
    {{
        let prev_head = prev_head_raw.trim();
        if prev_head != target_cid
            && let Ok(Some(old_kids)) = read_gitmodules_in_git_commit(&module_git_dir, prev_head)
            && let Ok(old_links) = read_gitlinks_in_git_commit(&module_git_dir, prev_head)
        {{
            let new_kids_paths: std::collections::HashSet<String> =
                read_gitmodules_in_git_commit(&module_git_dir, target_cid)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|e| e.path)
                    .collect();
            for old_kid in old_kids {{
                if !new_kids_paths.contains(&old_kid.path)
                    && let Some(old_kid_cid) = old_links.get(&old_kid.path)
                {{
                    let mut child_chain = module_chain.to_vec();
                    child_chain.push(old_kid.name);
                    prune_submodule_worktree_recursive(
                        super_git_dir,
                        &child_chain,
                        &sub_worktree.join(&old_kid.path),
                        old_kid_cid,
                        &sub_worktree,
                    )?;
                }}
            }}
        }}
    }}

    let canon_wt = fs::canonicalize(&sub_worktree).unwrap_or_else(|_| sub_worktree.clone());
    let canon_gd = fs::canonicalize(&module_git_dir).unwrap_or_else(|_| module_git_dir.clone());
    let rel_gitdir = file_util::relative_path(&canon_wt, &canon_gd);
    let rel_worktree = file_util::relative_path(&canon_gd, &canon_wt);

    let gitfile_path = sub_worktree.join(".git");
    if gitfile_path.is_file() || !gitfile_path.exists() {{
        fs::write(&gitfile_path, format!("gitdir: {{}}\n", rel_gitdir.display()))?;
        drop(run_git_cmd(Some(&module_git_dir), None, &["config", "core.bare", "false"]));
        drop(run_git_cmd(
            Some(&module_git_dir),
            None,
            &["config", "core.worktree", &rel_worktree.to_string_lossy()],
        ));
    }}

    run_git_cmd(
        Some(&module_git_dir),
        Some(&sub_worktree),
        &["checkout", "--force", "--detach", target_cid],
    )?;

    if let Some(child_entries) = read_gitmodules_in_git_commit(&module_git_dir, target_cid)? {{
        let child_links = read_gitlinks_in_git_commit(&module_git_dir, target_cid)?;
        for child in child_entries {{
            if let Some(child_cid) = child_links.get(&child.path) {{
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
            }}
        }}
    }}

    Ok(())
}}

fn fetch_node_recursive(
    super_git_dir: &Path,
    module_chain: &[String],
    parent_url: &str,
    entry: &SubmoduleConfigEntry,
    target_cid: &str,
    guard: &SubmoduleCycleGuard,
) -> Result<(), SubmoduleCoordinatorError> {{
    let resolved_url = resolve_submodule_url(parent_url, &entry.url);
    let next_guard = guard.descend(&resolved_url, target_cid)?;
    let module_git_dir = absorbed_module_git_dir(super_git_dir, module_chain);
    if !ensure_absorbed_module_commit(&module_git_dir, &resolved_url, target_cid)? {{
        return Ok(());
    }}
    if let Some(child_entries) = read_gitmodules_in_git_commit(&module_git_dir, target_cid)? {{
        let child_links = read_gitlinks_in_git_commit(&module_git_dir, target_cid)?;
        for child in child_entries {{
            if let Some(child_cid) = child_links.get(&child.path) {{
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
            }}
        }}
    }}
    Ok(())
}}

/// Fetches N-level Git submodule commits referenced by the given superproject `commit_ids`.
pub async fn fetch_submodules_for_commits(
    store: &Arc<Store>,
    commit_ids: Vec<CommitId>,
) -> Result<(), SubmoduleCoordinatorError> {{
    let Ok(git_backend) = get_git_backend(store) else {{
        return Ok(());
    }};
    let super_git_dir = git_backend.git_repo_path();
    let origin_url = resolve_super_origin_url(super_git_dir, super_git_dir);
    let guard = SubmoduleCycleGuard::default();

    for cid in commit_ids {{
        let Ok(commit) = store.get_commit_async(&cid).await else {{
            continue;
        }};
        let top_subs = read_top_level_submodules_from_tree(&commit.tree()).await?;
        for (entry, sub_cid) in top_subs {{
            let chain = vec![entry.name.clone()];
            fetch_node_recursive(super_git_dir, &chain, &origin_url, &entry, &sub_cid, &guard)?;
        }}
    }}
    Ok(())
}}

/// Reconciles all N hierarchical levels of Git submodules on disk during `Workspace::check_out`
/// (including `jj git clone`, `jj new`, `jj edit`, and `jj op restore`).
pub async fn reconcile_workspace_submodules(
    store: &Arc<Store>,
    workspace_root: &Path,
    old_tree: Option<&MergedTree>,
    new_tree: &MergedTree,
) -> Result<(), SubmoduleCoordinatorError> {{
    let Ok(git_backend) = get_git_backend(store) else {{
        return Ok(());
    }};
    let super_git_dir = git_backend.git_repo_path();
    let super_origin = resolve_super_origin_url(super_git_dir, workspace_root);

    let old_subs = match old_tree {{
        Some(prev) => read_top_level_submodules_from_tree(prev).await.unwrap_or_default(),
        None => Vec::new(),
    }};
    let new_subs = read_top_level_submodules_from_tree(new_tree).await?;

    let new_paths: std::collections::HashSet<&str> =
        new_subs.iter().map(|(e, _)| e.path.as_str()).collect();

    // Bottom-up pruning of submodules removed between `old_tree` and `new_tree` (Theorem T4).
    for (old_entry, old_cid) in &old_subs {{
        if !new_paths.contains(old_entry.path.as_str()) {{
            let chain = vec![old_entry.name.clone()];
            let sub_wt = workspace_root.join(&old_entry.path);
            prune_submodule_worktree_recursive(
                super_git_dir,
                &chain,
                &sub_wt,
                old_cid,
                workspace_root,
            )?;
        }}
    }}

    // Top-down N-level recursive materialization of active submodules.
    let guard = SubmoduleCycleGuard::default();
    for (entry, target_cid) in &new_subs {{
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
    }}

    Ok(())
}}
"#,
        slice_imports = slice_imports,
    );

    if slice >= 2 {
        code.push_str(
            r#"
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
                Some(TreeValue::GitSubmodule(CommitId::try_from_hex(&new_cid).expect("valid git commit hex"))),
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
"#,
        );
    }

    if slice >= 3 {
        code.push_str(
            r#"
fn rewrite_git_commit_with_child_gitlinks(
    module_git_dir: &Path,
    source_cid: &str,
    overrides: &[(String, String)],
) -> Result<String, SubmoduleCoordinatorError> {
    if overrides.is_empty() {
        return Ok(source_cid.to_string());
    }
    let tmp_idx_dir = tempfile::Builder::new()
        .prefix("jj-sub-idx-")
        .tempdir()?;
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
    let left_children = read_gitmodules_in_git_commit(&module_git_dir, left_cid)?.unwrap_or_default();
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
            if l_child != r_child && Some(l_child.as_str()) != b_child && Some(r_child.as_str()) != b_child {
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

    let eff_left = rewrite_git_commit_with_child_gitlinks(&module_git_dir, left_cid, &child_overrides)?;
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
                Some(TreeValue::GitSubmodule(CommitId::try_from_hex(&merged_hex).expect("valid git commit hex"))),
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
"#,
        );
    }

    code
}
