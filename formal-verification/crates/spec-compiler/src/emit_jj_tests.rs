pub fn render_lib_tests(slice: u8) -> String {
    let mut out = String::from(
        r###"// Copyright 2026 The Jujutsu Authors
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

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use jj_lib::git_submodules::SubmoduleCycleGuard;
use jj_lib::git_submodules::SubmoduleMerkleNode;
use jj_lib::git_submodules::SubmoduleSpecError;
use jj_lib::git_submodules::evaluate_merkle_spine;
use jj_lib::git_submodules::parse_gitmodules_bytes;
use jj_lib::git_submodules::resolve_submodule_url;
use jj_lib::git_submodules::validate_relative_submodule_path;
use jj_lib::repo::Repo as _;
use jj_lib::workspace::Workspace;
use pollster::FutureExt as _;
use tempfile::TempDir;
use testutils::TestResult;

fn run_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(["-c", "protocol.file.allow=always"])
        .args(["-c", "user.name=Test User"])
        .args(["-c", "user.email=test@example.com"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .expect("failed to invoke git");
    assert!(
        output.status.success(),
        "git {:?} in {} failed:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Builds a real N-level nested Git repository chain `repo_0 -> repo_1 -> ... -> repo_depth`
/// on disk and returns `(temp_dir, level_repo_paths, level_initial_commits)`.
fn create_n_level_git_hierarchy(depth: usize) -> (TempDir, Vec<PathBuf>, Vec<String>) {
    let tmp = tempfile::Builder::new()
        .prefix("jj-nlevel-sub-")
        .tempdir()
        .unwrap();
    let mut paths = vec![PathBuf::new(); depth + 1];
    let mut commits = vec![String::new(); depth + 1];

    // Build bottom-up from deepest leaf `depth` up to superproject `0`
    for level in (0..=depth).rev() {
        let repo_dir = tmp.path().join(format!("origin_level_{level}"));
        fs::create_dir_all(&repo_dir).unwrap();
        run_git(&repo_dir, &["init"]);
        fs::write(
            repo_dir.join(format!("file_L{level}.txt")),
            format!("level-{level}-v1\n"),
        )
        .unwrap();
        run_git(&repo_dir, &["add", "."]);

        if level < depth {
            let child_url = paths[level + 1].to_str().unwrap();
            let sub_rel = format!("nested/sub_L{}", level + 1);
            run_git(&repo_dir, &["submodule", "add", child_url, &sub_rel]);
        }

        // Also add a clean sibling submodule at level 0 to test Frame Isolation
        if level == 0 {
            let sib_origin = tmp.path().join("origin_sibling");
            fs::create_dir_all(&sib_origin).unwrap();
            run_git(&sib_origin, &["init"]);
            fs::write(sib_origin.join("sibling.txt"), "sibling-clean\n").unwrap();
            run_git(&sib_origin, &["add", "."]);
            run_git(&sib_origin, &["commit", "-m", "init sibling"]);
            run_git(
                &repo_dir,
                &["submodule", "add", sib_origin.to_str().unwrap(), "sibling_sub"],
            );
        }

        run_git(&repo_dir, &["commit", "-m", &format!("init level {level}")]);
        commits[level] = run_git(&repo_dir, &["rev-parse", "HEAD"]);
        paths[level] = repo_dir;
    }

    (tmp, paths, commits)
}

#[test]
fn test_spec_gitmodules_parser_and_adversarial_validation() {
    // Valid multi-entry .gitmodules with comments and quotes
    let raw = br#"
        # Top comment
        [submodule "core/alpha"]
            path = libs/alpha
            url = ../alpha.git ; inline comment
            branch = main
        [submodule "beta"]
            path = "vendor/beta"
            url = "https://example.com/beta.git"
    "#;
    let parsed = parse_gitmodules_bytes(raw).expect("valid .gitmodules");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].name, "core/alpha");
    assert_eq!(parsed[0].path, "libs/alpha");
    assert_eq!(parsed[0].url, "../alpha.git");
    assert_eq!(parsed[0].branch.as_deref(), Some("main"));
    assert_eq!(parsed[1].path, "vendor/beta");

    // Path traversal & reserved segment rejection (Theorem T1a)
    assert!(matches!(
        validate_relative_submodule_path("../escape"),
        Err(SubmoduleSpecError::ReservedPathSegment { .. })
    ));
    assert!(matches!(
        validate_relative_submodule_path("a/../../b"),
        Err(SubmoduleSpecError::ReservedPathSegment { .. })
    ));
    assert!(matches!(
        validate_relative_submodule_path("a/.git/hooks"),
        Err(SubmoduleSpecError::ReservedPathSegment { .. })
    ));
    assert!(matches!(
        validate_relative_submodule_path("a/.jj/repo"),
        Err(SubmoduleSpecError::ReservedPathSegment { .. })
    ));
    assert!(matches!(
        validate_relative_submodule_path("/abs/path"),
        Err(SubmoduleSpecError::InvalidRelativePath(_))
    ));

    // Prefix-overlapping sibling paths rejected
    let overlapping = br#"
        [submodule "a"]
            path = libs/foo
            url = https://example.com/a.git
        [submodule "b"]
            path = libs/foo/bar
            url = https://example.com/b.git
    "#;
    assert!(matches!(
        parse_gitmodules_bytes(overlapping),
        Err(SubmoduleSpecError::OverlappingSubmodulePaths { .. })
    ));

    // CycleGuard rejects direct & indirect cycles and depth overflow (Theorem T1b)
    let g0 = SubmoduleCycleGuard::new(3);
    let g1 = g0.descend("repoA", "c1").unwrap();
    let g2 = g1.descend("repoB", "c2").unwrap();
    assert!(matches!(
        g2.descend("repoA", "c3"),
        Err(SubmoduleSpecError::CycleDetected { .. })
    ));
    let g3 = g2.descend("repoC", "c3").unwrap();
    assert!(matches!(
        g3.descend("repoD", "c4"),
        Err(SubmoduleSpecError::RecursionLimitExceeded { depth: 4, limit: 3 })
    ));

    // Relative URL resolution
    assert_eq!(
        resolve_submodule_url("https://github.com/org/super.git", "../sub.git"),
        "https://github.com/org/sub.git"
    );

    // Merkle spine frame isolation (Theorem T2)
    let tree = SubmoduleMerkleNode {
        name: "root".to_string(),
        rel_path: "root".to_string(),
        commit_id: "c0".to_string(),
        local_dirty: false,
        children: vec![
            SubmoduleMerkleNode {
                name: "dirty_branch".to_string(),
                rel_path: "dirty_branch".to_string(),
                commit_id: "c_dirty_0".to_string(),
                local_dirty: false,
                children: vec![SubmoduleMerkleNode {
                    name: "deep_leaf".to_string(),
                    rel_path: "deep_leaf".to_string(),
                    commit_id: "c_leaf_0".to_string(),
                    local_dirty: true,
                    children: vec![],
                }],
            },
            SubmoduleMerkleNode {
                name: "clean_sibling".to_string(),
                rel_path: "clean_sibling".to_string(),
                commit_id: "c_clean_0".to_string(),
                local_dirty: false,
                children: vec![],
            },
        ],
    };
    let mut seq = 0u32;
    let (snapped, changed) = evaluate_merkle_spine(&tree, &mut |name, _old, _kids| {
        seq += 1;
        format!("{name}_new_{seq}")
    });
    assert!(changed);
    assert_eq!(snapped.children[1].commit_id, "c_clean_0");
    assert_eq!(snapped.children[0].children[0].commit_id, "deep_leaf_new_1");
    assert_eq!(snapped.children[0].commit_id, "dirty_branch_new_2");
}

#[test]
fn test_phase1_five_level_recursive_materialization_and_revision_switch() -> TestResult {
    // 5-level nested hierarchy: root (L0) -> L1 -> L2 -> L3 -> L4 -> L5
    let (tmp, origins, initial_commits) = create_n_level_git_hierarchy(5);
    let settings = testutils::user_settings();

    // Advance L5 in upstream and record a second commit in L0..L5
    fs::write(origins[5].join("file_L5.txt"), "level-5-v2\n")?;
    run_git(&origins[5], &["add", "."]);
    run_git(&origins[5], &["commit", "-m", "L5 v2"]);
    let mut v2_commits = initial_commits.clone();
    v2_commits[5] = run_git(&origins[5], &["rev-parse", "HEAD"]);
    for level in (0..5).rev() {
        let child_rel = format!("nested/sub_L{}", level + 1);
        let child_wt = origins[level].join(&child_rel);
        run_git(&child_wt, &["fetch", "origin"]);
        run_git(&child_wt, &["checkout", &v2_commits[level + 1]]);
        run_git(&origins[level], &["add", &child_rel]);
        run_git(&origins[level], &["commit", "-m", &format!("bump L{}", level + 1)]);
        v2_commits[level] = run_git(&origins[level], &["rev-parse", "HEAD"]);
    }

    // Initialize colocated jj workspace from cloned Git repo with 5-level submodules
    let clone_dir = tmp.path().join("colocated_wc");
    run_git(tmp.path(), &["clone", origins[0].to_str().unwrap(), clone_dir.to_str().unwrap()]);
    let (mut ws, repo) = Workspace::init_external_git(
        &settings,
        &clone_dir,
        jj_core::ref_name::WorkspaceName::DEFAULT,
        &clone_dir.join(".git"),
    )
    .block_on()?;

    // Import Git refs so both v1 and v2 commits are in jj's store
    let mut tx = repo.start_transaction();
    jj_lib::git::import_refs(tx.repo_mut(), &jj_lib::git::GitImportOptions {
        abandon_unreachable_commits: false,
        record_synthetic_predecessors: false,
        remote_auto_track_bookmarks: std::collections::HashMap::new(),
    }).block_on()?;
    let repo = tx.commit("import git refs").block_on()?;

    let commit_v2 = repo
        .store()
        .get_commit(&jj_core::backend::CommitId::try_from_hex(&v2_commits[0]).unwrap())?;
    let commit_v1 = repo
        .store()
        .get_commit(&jj_core::backend::CommitId::try_from_hex(&initial_commits[0]).unwrap())?;

    // Check out v2: all 5 nested levels + sibling must materialize automatically!
    ws.check_out(repo.op_id().clone(), None, &commit_v2).block_on()?;

    let l5_file = clone_dir
        .join("nested/sub_L1/nested/sub_L2/nested/sub_L3/nested/sub_L4/nested/sub_L5/file_L5.txt");
    assert_eq!(fs::read_to_string(&l5_file)?, "level-5-v2\n");
    assert_eq!(
        fs::read_to_string(clone_dir.join("sibling_sub/sibling.txt"))?,
        "sibling-clean\n"
    );

    // Verify absorbed bare stores exist at all 5 nested levels under .git/modules/...
    let absorbed_l5 = clone_dir.join(
        ".git/modules/nested/sub_L1/modules/nested/sub_L2/modules/nested/sub_L3/modules/nested/sub_L4/modules/nested/sub_L5",
    );
    assert!(absorbed_l5.join("HEAD").is_file());

    // Switch back to historical commit v1: depth-5 leaf must roll back cleanly to v1!
    ws.check_out(repo.op_id().clone(), Some(&commit_v2.tree()), &commit_v1)
        .block_on()?;
    assert_eq!(fs::read_to_string(&l5_file)?, "level-5-v1\n");

    Ok(())
}
"###,
    );

    if slice >= 2 {
        out.push_str(
            r###"
#[test]
fn test_phase2_bottom_up_lazy_merkle_snapshot_across_four_levels() -> TestResult {
    let (tmp, origins, initial_commits) = create_n_level_git_hierarchy(4);
    let settings = testutils::user_settings();

    let wc_dir = tmp.path().join("wc_phase2");
    run_git(
        tmp.path(),
        &["clone", origins[0].to_str().unwrap(), wc_dir.to_str().unwrap()],
    );
    let (mut ws, repo) = Workspace::init_external_git(
        &settings,
        &wc_dir,
        jj_core::ref_name::WorkspaceName::DEFAULT,
        &wc_dir.join(".git"),
    )
    .block_on()?;
    let mut tx = repo.start_transaction();
    jj_lib::git::import_refs(tx.repo_mut(), &jj_lib::git::GitImportOptions {
        abandon_unreachable_commits: false,
        record_synthetic_predecessors: false,
        remote_auto_track_bookmarks: std::collections::HashMap::new(),
    }).block_on()?;
    let repo = tx.commit("import").block_on()?;

    let base_commit = repo
        .store()
        .get_commit(&jj_core::backend::CommitId::try_from_hex(&initial_commits[0]).unwrap())?;
    ws.check_out(repo.op_id().clone(), None, &base_commit).block_on()?;

    // Modify ONLY a file at depth 4 (`sub_L1 -> sub_L2 -> sub_L3 -> sub_L4`)
    let deep_file =
        wc_dir.join("nested/sub_L1/nested/sub_L2/nested/sub_L3/nested/sub_L4/file_L4.txt");
    fs::write(&deep_file, "edited-deep-at-L4\n")?;

    let (updated_tree, changed) = jj_lib::git_submodules::snapshot_working_copy_submodules(
        repo.store(),
        ws.workspace_root(),
        &base_commit.tree(),
    )
    .block_on()?;
    assert!(changed, "deep L4 edit must bubble up to superproject tree");

    // Frame Isolation check: sibling_sub was clean, so its CommitId MUST be strictly unchanged!
    let sib_path = jj_core::repo_path::RepoPath::from_internal_string("sibling_sub").unwrap();
    assert_eq!(
        updated_tree.path_value(sib_path).block_on()?,
        base_commit.tree().path_value(sib_path).block_on()?,
        "clean sibling submodule must have zero phantom commits"
    );

    // Spine Completeness check: top-level `nested/sub_L1` CommitId MUST have advanced!
    let l1_path = jj_core::repo_path::RepoPath::from_internal_string("nested/sub_L1").unwrap();
    assert_ne!(
        updated_tree.path_value(l1_path).block_on()?,
        base_commit.tree().path_value(l1_path).block_on()?,
        "ancestor spine gitlink must advance"
    );

    // Immediate re-snapshot without edits MUST be strictly idempotent (`changed == false`)!
    let (tree_pass2, changed_pass2) = jj_lib::git_submodules::snapshot_working_copy_submodules(
        repo.store(),
        ws.workspace_root(),
        &updated_tree,
    )
    .block_on()?;
    assert!(!changed_pass2);
    assert_eq!(tree_pass2.tree_ids(), updated_tree.tree_ids());

    Ok(())
}
"###,
        );
    }

    if slice >= 3 {
        out.push_str(
            r###"
#[test]
fn test_phase3_recursive_three_way_content_merge_and_conflict_preservation() -> TestResult {
    let (tmp, origins, initial_commits) = create_n_level_git_hierarchy(3);
    let settings = testutils::user_settings();

    let wc_dir = tmp.path().join("wc_phase3");
    run_git(
        tmp.path(),
        &["clone", origins[0].to_str().unwrap(), wc_dir.to_str().unwrap()],
    );
    let (mut ws, repo) = Workspace::init_external_git(
        &settings,
        &wc_dir,
        jj_core::ref_name::WorkspaceName::DEFAULT,
        &wc_dir.join(".git"),
    )
    .block_on()?;
    let mut tx = repo.start_transaction();
    jj_lib::git::import_refs(tx.repo_mut(), &jj_lib::git::GitImportOptions {
        abandon_unreachable_commits: false,
        record_synthetic_predecessors: false,
        remote_auto_track_bookmarks: std::collections::HashMap::new(),
    }).block_on()?;
    let repo = tx.commit("import").block_on()?;

    let base_commit = repo
        .store()
        .get_commit(&jj_core::backend::CommitId::try_from_hex(&initial_commits[0]).unwrap())?;
    ws.check_out(repo.op_id().clone(), None, &base_commit).block_on()?;

    // Branch A: add `alpha.txt` at depth 3 (`sub_L1/sub_L2/sub_L3`)
    let l3_dir = wc_dir.join("nested/sub_L1/nested/sub_L2/nested/sub_L3");
    fs::write(l3_dir.join("alpha.txt"), "from-branch-A\n")?;
    let (tree_a, changed_a) = jj_lib::git_submodules::snapshot_working_copy_submodules(
        repo.store(),
        ws.workspace_root(),
        &base_commit.tree(),
    )
    .block_on()?;
    assert!(changed_a);
    let mut tx = repo.start_transaction();
    let commit_a = tx
        .repo_mut()
        .new_commit(vec![base_commit.id().clone()], tree_a)
        .set_description("branch A deep edit")
        .write()
        .block_on()?;
    let repo = tx.commit("commit A").block_on()?;

    // Reset back to base_commit, then create Branch B: add disjoint `beta.txt` at depth 3
    ws.check_out(repo.op_id().clone(), None, &base_commit)
        .block_on()?;
    assert!(!l3_dir.join("alpha.txt").exists());
    fs::write(l3_dir.join("beta.txt"), "from-branch-B\n")?;
    let (tree_b, changed_b) = jj_lib::git_submodules::snapshot_working_copy_submodules(
        repo.store(),
        ws.workspace_root(),
        &base_commit.tree(),
    )
    .block_on()?;
    assert!(changed_b);
    let mut tx = repo.start_transaction();
    let commit_b = tx
        .repo_mut()
        .new_commit(vec![base_commit.id().clone()], tree_b)
        .set_description("branch B deep edit")
        .write()
        .block_on()?;
    let repo = tx.commit("commit B").block_on()?;

    // 1. Disjoint edits at depth 3 MUST auto-merge cleanly via `jj_lib::rewrite::merge_commit_trees`!
    let merged_clean =
        jj_lib::rewrite::merge_commit_trees(repo.as_ref(), &[commit_a.clone(), commit_b])
            .block_on()?;
    assert!(
        !merged_clean.has_conflict(),
        "disjoint edits at depth 3 must resolve cleanly without gitlink conflict"
    );

    let mut tx = repo.start_transaction();
    let merged_commit = tx
        .repo_mut()
        .new_commit(vec![commit_a.id().clone()], merged_clean)
        .set_description("merged A+B")
        .write()
        .block_on()?;
    let repo = tx.commit("write merged").block_on()?;

    ws.check_out(repo.op_id().clone(), None, &merged_commit)
        .block_on()?;
    assert_eq!(fs::read_to_string(l3_dir.join("alpha.txt"))?, "from-branch-A\n");
    assert_eq!(fs::read_to_string(l3_dir.join("beta.txt"))?, "from-branch-B\n");

    // 2. True conflicting edit on the SAME line at depth 3 MUST preserve first-class conflict!
    ws.check_out(repo.op_id().clone(), Some(&merged_commit.tree()), &base_commit)
        .block_on()?;
    fs::write(l3_dir.join("file_L3.txt"), "conflicting-side-1\n")?;
    let (tree_c1, _) = jj_lib::git_submodules::snapshot_working_copy_submodules(
        repo.store(),
        ws.workspace_root(),
        &base_commit.tree(),
    )
    .block_on()?;
    let mut tx = repo.start_transaction();
    let commit_c1 = tx
        .repo_mut()
        .new_commit(vec![base_commit.id().clone()], tree_c1)
        .write()
        .block_on()?;
    let repo = tx.commit("c1").block_on()?;

    ws.check_out(repo.op_id().clone(), None, &base_commit)
        .block_on()?;
    fs::write(l3_dir.join("file_L3.txt"), "conflicting-side-2\n")?;
    let (tree_c2, _) = jj_lib::git_submodules::snapshot_working_copy_submodules(
        repo.store(),
        ws.workspace_root(),
        &base_commit.tree(),
    )
    .block_on()?;
    let mut tx = repo.start_transaction();
    let commit_c2 = tx
        .repo_mut()
        .new_commit(vec![base_commit.id().clone()], tree_c2)
        .write()
        .block_on()?;
    let repo = tx.commit("c2").block_on()?;

    let merged_conflicted =
        jj_lib::rewrite::merge_commit_trees(repo.as_ref(), &[commit_c1, commit_c2]).block_on()?;
    assert!(
        merged_conflicted.has_conflict(),
        "irreducible inner file conflict at depth 3 must lift to first-class Jujutsu conflict"
    );

    Ok(())
}
"###,
        );
    }

    out
}

pub fn render_cli_tests(slice: u8) -> String {
    let mut out = String::from(
        r###"// Copyright 2026 The Jujutsu Authors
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

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::common::TestEnvironment;

fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "protocol.file.allow=always"])
        .args(["-c", "user.name=Test User"])
        .args(["-c", "user.email=test@example.com"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .expect("git command");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_cli_n_level_git_clone_and_bottom_up_snapshot() {
    let test_env = TestEnvironment::default();
    let root = test_env.env_root();

    // Build 3-level Git repo chain: origin_L0 -> origin_L1 -> origin_L2
    let l2 = root.join("origin_L2");
    let l1 = root.join("origin_L1");
    let l0 = root.join("origin_L0");
    for (idx, dir) in [(2, &l2), (1, &l1), (0, &l0)] {
        fs::create_dir_all(dir).unwrap();
        git_in(dir, &["init"]);
        fs::write(dir.join(format!("f{idx}.txt")), format!("init-{idx}\n")).unwrap();
        git_in(dir, &["add", "."]);
        if idx == 1 {
            git_in(dir, &["submodule", "add", l2.to_str().unwrap(), "sub2"]);
        } else if idx == 0 {
            git_in(dir, &["submodule", "add", l1.to_str().unwrap(), "sub1"]);
        }
        git_in(dir, &["commit", "-m", &format!("init L{idx}")]);
    }

    // Clone with `jj git clone --no-colocate` (pure Jujutsu workspace!) AND verify recursive materialization
    let work_root = test_env.work_dir("");
    work_root
        .run_jj(["git", "clone", "--no-colocate", l0.to_str().unwrap(), "pure_jj"])
        .success();

    let pure_wc = test_env.work_dir("pure_jj");
    let deep_f2 = pure_wc.root().join("sub1/sub2/f2.txt");
    assert_eq!(fs::read_to_string(&deep_f2).unwrap(), "init-2\n");

    // Modify leaf at depth 2 inside pure Jujutsu workspace and run `jj status` / `jj diff --summary`
    fs::write(&deep_f2, "modified-in-pure-jj\n").unwrap();
    let diff_out = pure_wc.run_jj(["diff", "--summary"]);
    diff_out.clone().success();
    assert!(
        diff_out.stdout.raw().contains("M sub1"),
        "expected top-level gitlink modification in jj diff --summary, got: {}",
        diff_out.stdout.raw()
    );
}
"###,
    );

    if slice >= 3 {
        out.push_str(
            r###"
#[test]
fn test_cli_n_level_merge_and_op_restore_exact_rollback() {
    let test_env = TestEnvironment::default();
    let root = test_env.env_root();

    let l2 = root.join("op_L2");
    let l1 = root.join("op_L1");
    let l0 = root.join("op_L0");
    for (idx, dir) in [(2, &l2), (1, &l1), (0, &l0)] {
        fs::create_dir_all(dir).unwrap();
        git_in(dir, &["init"]);
        fs::write(dir.join(format!("base{idx}.txt")), format!("v1-{idx}\n")).unwrap();
        git_in(dir, &["add", "."]);
        if idx == 1 {
            git_in(dir, &["submodule", "add", l2.to_str().unwrap(), "sub2"]);
        } else if idx == 0 {
            git_in(dir, &["submodule", "add", l1.to_str().unwrap(), "sub1"]);
        }
        git_in(dir, &["commit", "-m", &format!("base L{idx}")]);
    }

    let work_root = test_env.work_dir("");
    work_root
        .run_jj(["git", "clone", "--colocate", l0.to_str().unwrap(), "app"])
        .success();
    let app = test_env.work_dir("app");
    let f2_path = app.root().join("sub1/sub2/base2.txt");
    assert_eq!(fs::read_to_string(&f2_path).unwrap(), "v1-2\n");

    // Capture baseline operation ID right after clone
    let op_id_out = app
        .run_jj(["op", "log", "--no-graph", "-n", "1", "-T", "self.id().short()"])
        .success();
    let baseline_op = op_id_out.stdout.raw().trim().to_string();

    // Mutate depth-2 submodule across two divergent branches and merge them with `jj new`!
    app.run_jj(["new", "-m", "branch-left"]).success();
    fs::write(app.root().join("sub1/sub2/left.txt"), "left-ok\n").unwrap();
    app.run_jj(["status"]).success();

    app.run_jj(["new", "@-", "-m", "branch-right"]).success();
    assert!(!app.root().join("sub1/sub2/left.txt").exists());
    fs::write(app.root().join("sub1/sub2/right.txt"), "right-ok\n").unwrap();
    app.run_jj(["status"]).success();

    // Content-aware 3-way merge via `jj new` across both branches!
    app.run_jj([
        "new",
        "description(substring:'branch-left')",
        "description(substring:'branch-right')",
        "-m",
        "merged",
    ])
    .success();
    assert_eq!(
        fs::read_to_string(app.root().join("sub1/sub2/left.txt")).unwrap(),
        "left-ok\n"
    );
    assert_eq!(
        fs::read_to_string(app.root().join("sub1/sub2/right.txt")).unwrap(),
        "right-ok\n"
    );

    // Mutate base2.txt as well
    fs::write(&f2_path, "v99-mutated\n").unwrap();
    app.run_jj(["status"]).success();

    // Execute `jj op restore <baseline_op>` (Theorem T4): all N levels must revert to exact baseline!
    app.run_jj(["op", "restore", &baseline_op]).success();
    assert_eq!(fs::read_to_string(&f2_path).unwrap(), "v1-2\n");
    assert!(!app.root().join("sub1/sub2/left.txt").exists());
    assert!(!app.root().join("sub1/sub2/right.txt").exists());
}
"###,
        );
    }

    out
}
