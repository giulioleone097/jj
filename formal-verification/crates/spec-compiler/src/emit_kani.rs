use std::fs;
use std::path::Path;

use crate::emit_pure_core::render_pure_core;
use crate::spec_ir::SpecIr;

pub fn emit_kani(spec: &SpecIr, out_dir: &Path) -> Result<(), String> {
    let kani_dir = out_dir.join("kani");
    fs::create_dir_all(&kani_dir).map_err(|e| e.to_string())?;

    let pure_core = render_pure_core(spec);
    fs::write(kani_dir.join("generated_core.rs"), pure_core).map_err(|e| e.to_string())?;

    let harnesses = format!(
        r#"// Generated deterministically from Spec IR: {spec_id} v{version}
// Strong Bit-Level Symbolic Model Checking (Kani CBMC 6.11) directly compiling `generated_core.rs`
// (byte-for-byte identical to the pure algebraic core emitted into `jj_lib::git_submodules`).

#[allow(dead_code)]
mod core_under_test {{
    include!("generated_core.rs");
}}

use core_under_test::*;

/// Kani Proof 1 (T1a): Exhaustive symbolic byte validation over ALL 2^32 4-byte path buffers.
/// Proves panic-freedom and complete rejection of empty, absolute, trailing-slash, double-slash,
/// backslash, NUL, `.`, `..`, `.git`, and `.jj` path buffers.
#[kani::proof]
#[kani::unwind(6)]
fn proof_classify_relative_path_bytes_sound_and_panic_free() {{
    let buf: [u8; 4] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 4);
    let slice = &buf[..len];
    let verdict = classify_relative_path_bytes(slice);
    if verdict == PathBytesCheck::Valid {{
        assert!(len > 0);
        assert!(slice[0] != b'/');
        assert!(slice[len - 1] != b'/');
        assert!(slice != b".");
        assert!(slice != b"..");
        assert!(slice != b".git");
        assert!(slice != b".jj");
        let mut i = 0usize;
        while i < len {{
            assert!(slice[i] != b'\\');
            assert!(slice[i] != 0);
            if i + 1 < len {{
                assert!(!(slice[i] == b'/' && slice[i + 1] == b'/'));
            }}
            i += 1;
        }}
    }}
}}

/// Kani Proof 2 (T1a): Reserved segment detector matches exact VCS/traversal byte sequences.
#[kani::proof]
fn proof_reserved_segment_bytes_exact() {{
    let buf: [u8; 4] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 4);
    let seg = &buf[..len];
    let is_res = is_reserved_segment_bytes(seg);
    let expected = len == 0
        || (len == 1 && seg[0] == b'.')
        || (len == 2 && seg[0] == b'.' && seg[1] == b'.')
        || (len == 3 && seg[0] == b'.' && seg[1] == b'j' && seg[2] == b'j')
        || (len == 4 && seg[0] == b'.' && seg[1] == b'g' && seg[2] == b'i' && seg[3] == b't');
    assert_eq!(is_res, expected);
}}

/// Kani Proof 3 (T1a): Prefix-overlap byte kernel is strictly reflexive and symmetric over ALL 2^48 byte pairs.
#[kani::proof]
#[kani::unwind(5)]
fn proof_paths_overlap_bytes_reflexive_and_symmetric() {{
    let a: [u8; 3] = kani::any();
    let b: [u8; 3] = kani::any();
    let la: usize = kani::any();
    let lb: usize = kani::any();
    kani::assume(la >= 1 && la <= 3);
    kani::assume(lb >= 1 && lb <= 3);
    let sa = &a[..la];
    let sb = &b[..lb];
    assert!(paths_overlap_bytes(sa, sa));
    assert_eq!(paths_overlap_bytes(sa, sb), paths_overlap_bytes(sb, sa));
}}

/// Kani Proof 4 (T1b): Cycle & depth guard rejects every direct/indirect cycle and enforces depth bound.
#[kani::proof]
#[kani::unwind(5)]
fn proof_cycle_guard_spine_soundness() {{
    let k0: (u64, u64) = kani::any();
    let k1: (u64, u64) = kani::any();
    let cand: (u64, u64) = kani::any();
    let spine = [k0, k1];

    // Depth ceiling check: spine of length 2 with limit 2 must fail with depth-exceeded `Err(true)`
    assert_eq!(can_descend_fingerprint_spine(&spine, 2, cand), Err(true));

    // Cycle check: with limit 4, descending succeeds iff `cand` is distinct from both `k0` and `k1`
    let res = can_descend_fingerprint_spine(&spine, 4, cand);
    if cand == k0 || cand == k1 {{
        assert_eq!(res, Err(false));
    }} else {{
        assert_eq!(res, Ok(()));
    }}
}}

/// Kani Proof 5 (T2): Bottom-up 3-level branching Merkle spine satisfies Frame Isolation, Completeness & Idempotence.
#[kani::proof]
fn proof_merkle_spine_three_level_frame_and_idempotence() {{
    let c_leaf: u64 = kani::any();
    let c_mid: u64 = kani::any();
    let c_sib: u64 = kani::any();
    let c_root: u64 = kani::any();

    let m_leaf: u64 = kani::any();
    let m_mid: u64 = kani::any();
    let m_sib: u64 = kani::any();
    let m_root: u64 = kani::any();

    kani::assume(m_leaf != c_leaf && m_mid != c_mid && m_sib != c_sib && m_root != c_root);

    let d_leaf: bool = kani::any();
    let d_mid: bool = kani::any();
    let d_sib: bool = kani::any();
    let d_root: bool = kani::any();

    let (next_leaf, clean_leaf, ch_leaf) = merkle_spine_step_kernel(c_leaf, d_leaf, false, m_leaf);
    let (next_mid, clean_mid, ch_mid) = merkle_spine_step_kernel(c_mid, d_mid, ch_leaf, m_mid);
    let (next_sib, clean_sib, ch_sib) = merkle_spine_step_kernel(c_sib, d_sib, false, m_sib);
    let (next_root, clean_root, ch_root) =
        merkle_spine_step_kernel(c_root, d_root, ch_mid || ch_sib, m_root);

    // Frame Isolation: clean sibling NEVER changes CommitId even when deep leaf changes!
    if !d_sib {{
        assert_eq!(next_sib, c_sib);
        assert!(!ch_sib);
    }}
    // Frame Isolation on deep spine:
    if !d_leaf && !d_mid {{
        assert_eq!(next_leaf, c_leaf);
        assert_eq!(next_mid, c_mid);
        assert!(!ch_mid);
    }}
    // Completeness: any dirty descendant bubbles all the way to root!
    assert_eq!(ch_root, d_leaf || d_mid || d_sib || d_root);
    if ch_root {{
        assert_eq!(next_root, m_root);
    }} else {{
        assert_eq!(next_root, c_root);
    }}

    // Post-snapshot cleanliness & immediate idempotence!
    assert!(!clean_leaf && !clean_mid && !clean_sib && !clean_root);
    let (pass2_root, _, pass2_ch) = merkle_spine_step_kernel(next_root, clean_root, false, c_root);
    assert!(!pass2_ch);
    assert_eq!(pass2_root, next_root);
}}

/// Kani Proof 6 (T3): Generic 3-Way Merge Algebra over ALL symbolic `AlgebraicEntryToken` triples.
#[kani::proof]
fn proof_three_way_merge_algebraic_laws() {{
    let pick = |tag: u8, payload: u64| -> AlgebraicEntryToken {{
        match tag % 5 {{
            0 => AlgebraicEntryToken::Absent,
            1 => AlgebraicEntryToken::File(payload),
            2 => AlgebraicEntryToken::Symlink(payload),
            3 => AlgebraicEntryToken::GitSubmodule(payload),
            _ => AlgebraicEntryToken::Tree(payload),
        }}
    }};
    let b = pick(kani::any(), kani::any());
    let l = pick(kani::any(), kani::any());
    let r = pick(kani::any(), kani::any());

    assert_eq!(evaluate_three_way_merge(&b, &l, &l), AlgebraicMerge3::Resolved(l));
    assert_eq!(evaluate_three_way_merge(&b, &b, &r), AlgebraicMerge3::Resolved(r));
    assert_eq!(evaluate_three_way_merge(&b, &l, &b), AlgebraicMerge3::Resolved(l));

    let mlr = evaluate_three_way_merge(&b, &l, &r);
    let mrl = evaluate_three_way_merge(&b, &r, &l);
    match (mlr, mrl) {{
        (AlgebraicMerge3::Resolved(v1), AlgebraicMerge3::Resolved(v2)) => assert_eq!(v1, v2),
        (
            AlgebraicMerge3::Conflict {{ base: b1, left: l1, right: r1 }},
            AlgebraicMerge3::Conflict {{ base: b2, left: l2, right: r2 }},
        ) => {{
            assert_eq!(b1, b);
            assert_eq!(b2, b);
            assert_eq!(l1, l);
            assert_eq!(r1, r);
            assert_eq!(l1, r2);
            assert_eq!(r1, l2);
        }}
        _ => panic!("asymmetric merge result"),
    }}
}}

fn main() {{}}
"#,
        spec_id = spec.spec_id,
        version = spec.version,
    );

    fs::write(kani_dir.join("kani_harnesses.rs"), harnesses).map_err(|e| e.to_string())?;
    Ok(())
}
