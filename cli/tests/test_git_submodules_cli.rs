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
