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
        .run_jj([
            "git",
            "clone",
            "--no-colocate",
            l0.to_str().unwrap(),
            "pure_jj",
        ])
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
        .run_jj([
            "op",
            "log",
            "--no-graph",
            "-n",
            "1",
            "-T",
            "self.id().short()",
        ])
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
