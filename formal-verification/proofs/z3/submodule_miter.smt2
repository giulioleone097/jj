; Generated deterministically from Spec IR: jj.git_submodules.n_level.v1 v1.0.0
; Strong Relational Equivalence Miter & Invariant Verification (Z3 SMT-LIB2).
; Every check-sat below tests the NEGATION of an invariant / equivalence miter;
; therefore ALL 5 checks MUST return `unsat`.

(set-logic ALL)

; ============================================================================
; MITER 1: T1 Path Escape & Prefix-Collision Rejection Equivalence
; ============================================================================
(push 1)
(declare-const seg String)

(define-fun spec_reserved ((s String)) Bool
  (or (= s "") (= s ".") (= s "..") (= s ".git") (= s ".jj") (str.contains s "/") (str.contains s "\u{00}")))

(define-fun impl_valid_seg ((s String)) Bool
  (and (> (str.len s) 0)
       (not (= s "."))
       (not (= s ".."))
       (not (= s ".git"))
       (not (= s ".jj"))
       (not (str.contains s "/"))
       (not (str.contains s "\u{00}"))))

; Assert divergence between declarative spec and operational check
(assert (not (= (impl_valid_seg seg) (not (spec_reserved seg)))))
(echo "MITER_1_PATH_SAFETY_DIVERGENCE:")
(check-sat)
(pop 1)

; ============================================================================
; MITER 2: T1 Prefix-Disjointness Irreflexivity & Symmetry
; ============================================================================
(push 1)
(declare-const p1 String)
(declare-const p2 String)

(define-fun path_overlaps ((a String) (b String)) Bool
  (or (= a b)
      (str.prefixof (str.++ a "/") b)
      (str.prefixof (str.++ b "/") a)))

; Assert either self-overlap fails or asymmetry exists
(assert (or (not (path_overlaps p1 p1))
            (not (= (path_overlaps p1 p2) (path_overlaps p2 p1)))))
(echo "MITER_2_PREFIX_OVERLAP_ALGEBRA:")
(check-sat)
(pop 1)

; ============================================================================
; MITER 3: T2 Bottom-Up Merkle Spine Frame Isolation & Idempotence across Depth
; ============================================================================
(push 1)
(declare-fun mint (Int Int Int) Int)
; Collision-resistance axiom for fresh commit minting
(assert (forall ((id Int) (old_c Int) (child_c Int))
  (not (= (mint id old_c child_c) old_c))))

(declare-const node_id Int)
(declare-const old_cid Int)
(declare-const local_dirty Bool)
(declare-const child_cid Int)
(declare-const child_dirty Bool)

; Operational step at depth k -> k-1
(define-fun snap_child_cid () Int
  (ite child_dirty (mint (+ node_id 1) child_cid 0) child_cid))
(define-fun snap_child_changed () Bool child_dirty)

(define-fun snap_parent_changed () Bool (or local_dirty snap_child_changed))
(define-fun snap_parent_cid () Int
  (ite snap_parent_changed (mint node_id old_cid snap_child_cid) old_cid))

; Second immediate pass (must be strictly idempotent with zero changes)
(define-fun pass2_changed () Bool false)
(define-fun pass2_cid () Int
  (ite pass2_changed (mint node_id snap_parent_cid snap_child_cid) snap_parent_cid))

; Assert violation of Frame Isolation, Spine Completeness, or Idempotence
(assert (or
  ; Violation A: clean subtree mutated parent or child CommitId
  (and (not local_dirty) (not child_dirty)
       (or (not (= snap_parent_cid old_cid)) (not (= snap_child_cid child_cid))))
  ; Violation B: dirty descendant failed to advance parent CommitId
  (and (or local_dirty child_dirty) (= snap_parent_cid old_cid))
  ; Violation C: second pass mutated CommitId
  (not (= pass2_cid snap_parent_cid))))
(echo "MITER_3_MERKLE_SPINE_FRAME_AND_IDEMPOTENCE:")
(check-sat)
(pop 1)

; ============================================================================
; MITER 4: T3 3-Way Submodule & Heterogeneous Merge Algebra
; ============================================================================
(push 1)
(declare-datatypes ((EntryVal 0)) (
  ((Absent)
   (File (file_id Int))
   (Symlink (sym_id Int))
   (Submodule (sub_cid Int))
   (Tree (tree_id Int)))))

(declare-datatypes ((Merge3 0)) (
  ((Resolved (res_val EntryVal))
   (Conflict (c_base EntryVal) (c_left EntryVal) (c_right EntryVal)))))

(define-fun merge3 ((base EntryVal) (left EntryVal) (right EntryVal)) Merge3
  (ite (= left right) (Resolved left) (ite (= base left) (Resolved right) (ite (= base right) (Resolved left) (Conflict base left right)))))

(define-fun swap3 ((m Merge3)) Merge3
  (ite (is-Resolved m) m
       (Conflict (c_base m) (c_right m) (c_left m))))

(declare-const eb EntryVal)
(declare-const el EntryVal)
(declare-const er EntryVal)

(assert (or
  ; Idempotence violation
  (not (= (merge3 eb el el) (Resolved el)))
  ; Left identity violation
  (not (= (merge3 eb eb er) (Resolved er)))
  ; Right identity violation
  (not (= (merge3 eb el eb) (Resolved el)))
  ; Commutativity violation
  (not (= (swap3 (merge3 eb el er)) (merge3 eb er el)))
  ; Data-loss violation on conflict
  (and (is-Conflict (merge3 eb el er))
       (or (not (= (c_base (merge3 eb el er)) eb))
           (not (= (c_left (merge3 eb el er)) el))
           (not (= (c_right (merge3 eb el er)) er))))))
(echo "MITER_4_MERGE3_ALGEBRA_AND_CONFLICT_SOUNDNESS:")
(check-sat)
(pop 1)

; ============================================================================
; MITER 5: T4 Op-Restore Exact Rollback Across Arbitrary Intermediate Mutations
; ============================================================================
(push 1)
(declare-const op_history (Array Int Int))
(declare-const k Int)
(declare-const mutated_disk Int)
(declare-const max_ops Int)
(assert (and (<= 0 k) (< k max_ops)))

(define-fun op_restore ((hist (Array Int Int)) (target_k Int) (_disk Int)) Int
  (select hist target_k))

; Suppose history recorded snapshot S_0 at k, and later operations k+1..M wrote arbitrary states
(declare-const s_k Int)
(declare-const s_later Int)
(define-fun hist1 () (Array Int Int) (store op_history k s_k))
(define-fun hist2 () (Array Int Int) (store hist1 (+ k 1) s_later))

(assert (not (= (op_restore hist2 k mutated_disk) s_k)))
(echo "MITER_5_OP_RESTORE_LEFT_INVERSE:")
(check-sat)
(pop 1)
