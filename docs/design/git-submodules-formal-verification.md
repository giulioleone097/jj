# Formal Verification & LIR AST Lowering Addendum: N-Level Git Submodules

This optional addendum packages the canonical declarative LIR AST specification
(`formal-verification/contracts/submodule_forest.lir.json`), the deterministic
Buck2 multi-target AST-lowering compiler (`formal-verification/crates/spec-compiler`,
including `lir_ast.rs` lowering LIR ADTs and pure expression/statement trees to
Rust and Z3 SMT-LIB2), and the four synchronized machine-checked formal
verification suites backing Jujutsu's N-level Git submodule engine (Refs jj-vcs/jj#494):

1. **Lean 4 (`formal-verification/proofs/lean4/SubmoduleForest.lean`)**:
   16 unbounded structural induction theorems (`forall N in Nat`, zero `sorry`,
   verified via `#print axioms`) covering path confinement (`T1a`), acyclic DAG
   termination (`T1b`), lazy Merkle spine frame isolation and idempotence (`T2`),
   3-way merge algebraic laws and zero-data-loss conflict lifting (`T3`), and
   exact left-inverse rollback under `jj op restore` (`T4`).
2. **Verus (`formal-verification/proofs/verus/submodule_engine_verus.rs`)**:
   15 SMT-backed Rust functional contract proofs (`0 errors`, zero `assume`,
   zero `external_body`).
3. **Kani (`formal-verification/proofs/kani/kani_harnesses.rs`)**:
   6 bit-level CBMC symbolic model-checking harnesses directly compiling
   `generated_core.rs` (`0` failed checks across 732 verification conditions).
4. **Z3 (`formal-verification/proofs/z3/submodule_miter.smt2`)**:
   5 relational equivalence miters lowered from the LIR AST returning `unsat`
   across all state transitions.
5. **Gate G6 Bit-for-Bit Reproducibility**:
   Running `buck2 run //:spec_compiler -- --spec contracts/submodule_forest.lir.json --jj-root <jj> --emit-jj-slice 3`
   on clean `upstream-main` reproduces the exact Git tree SHA-1
   `49db579a5604c8a78bf732f5189f5daf82a20930` committed in PRs 1-3 (`0` manual lines).
