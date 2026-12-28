mod lir_ast;
mod emit_jj;
mod emit_jj_tests;
mod emit_kani;
mod emit_lean4;
mod emit_pure_core;
mod emit_verus;
mod emit_z3;
mod spec_ir;

use std::env;
use std::path::PathBuf;
use std::process;

use spec_ir::SpecIr;

fn main() {
    if let Err(err) = run() {
        eprintln!("spec-compiler error: {err}");
        process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut spec_path = PathBuf::from("contracts/submodule_forest.lir.json");
    let mut proofs_out: Option<PathBuf> = None;
    let mut jj_root: Option<PathBuf> = None;
    let mut jj_slice: Option<u8> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--spec" => {
                i += 1;
                spec_path = PathBuf::from(args.get(i).ok_or("missing --spec value")?);
            }
            "--emit-proofs" => {
                i += 1;
                proofs_out = Some(PathBuf::from(
                    args.get(i).ok_or("missing --emit-proofs value")?,
                ));
            }
            "--jj-root" => {
                i += 1;
                jj_root = Some(PathBuf::from(args.get(i).ok_or("missing --jj-root value")?));
            }
            "--emit-jj-slice" => {
                i += 1;
                let s = args.get(i).ok_or("missing --emit-jj-slice value")?;
                jj_slice = Some(s.parse::<u8>().map_err(|_| "invalid slice number (1..=3)")?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    let spec = SpecIr::load(&spec_path)?;

    if let Some(out_dir) = proofs_out {
        emit_lean4::emit_lean4(&spec, &out_dir)?;
        emit_verus::emit_verus(&spec, &out_dir)?;
        emit_z3::emit_z3(&spec, &out_dir)?;
        emit_kani::emit_kani(&spec, &out_dir)?;
        println!(
            "Emitted synchronized Lean 4, Verus, Z3, and Kani suites for {} v{}",
            spec.spec_id, spec.version
        );
    }

    if let Some(slice) = jj_slice {
        let root = jj_root.ok_or("--emit-jj-slice requires --jj-root <path>")?;
        emit_jj::emit_jj_slice(&spec, &root, slice)?;
        println!(
            "Emitted deterministic Jujutsu Slice {slice} into {}",
            root.display()
        );
    }

    Ok(())
}
