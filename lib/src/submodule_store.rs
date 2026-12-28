// Copyright 2023-2026 The Jujutsu Authors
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
pub trait SubmoduleStore: Send + Sync + Debug {
    /// Returns the name of this submodule store implementation.
    fn name(&self) -> &str;

    /// Returns the absorbed bare Git repository path for an N-level `module_chain`
    /// rooted under `super_git_dir` (e.g. `<super_git_dir>/modules/<m1>/modules/<m2>`).
    fn absorbed_git_module_dir(&self, super_git_dir: &Path, module_chain: &[String]) -> PathBuf {
        let mut dir = super_git_dir.to_path_buf();
        for module_name in module_chain {
            dir.push("modules");
            for seg in module_name.split('/') {
                dir.push(seg);
            }
        }
        dir
    }
}
