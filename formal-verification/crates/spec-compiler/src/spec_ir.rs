use std::fs;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct SpecIr {
    pub spec_id: String,
    pub version: String,
    pub target_msrv: String,
    pub max_recursion_depth: usize,
    pub gitmodules_filename: String,
    pub absorbed_modules_dir: String,
    pub git_commit_mode: String,
    pub reserved_segments: Vec<String>,
    #[allow(dead_code)]
    pub invariant_ids: Vec<String>,
    #[allow(dead_code)]
    pub error_variants: Vec<String>,
    pub lir: crate::lir_ast::LirModule,
}

impl SpecIr {
    pub fn load(path: &Path) -> Result<Self, String> {
        let lir_path = if path.to_string_lossy().ends_with(".spec.json") {
            path.with_file_name("submodule_forest.lir.json")
        } else {
            path.to_path_buf()
        };
        let lir = crate::lir_ast::LirModule::load(&lir_path)?;
        let raw = fs::read_to_string(&lir_path)
            .map_err(|e| format!("failed to read spec {}: {e}", path.display()))?;
        let spec_id = extract_str(&raw, "spec_id")?;
        let version = extract_str(&raw, "version")?;
        let target_msrv = extract_str(&raw, "target_msrv")?;
        let max_recursion_depth = extract_usize(&raw, "max_recursion_depth")?;
        let gitmodules_filename = extract_str(&raw, "gitmodules_filename")?;
        let absorbed_modules_dir = extract_str(&raw, "absorbed_modules_dir")?;
        let git_commit_mode = extract_str(&raw, "git_commit_mode")?;
        let reserved_segments = extract_str_array(&raw, "reserved_segments")?;
        let error_variants = extract_str_array(&raw, "error_taxonomy")?;
        let invariant_ids = vec![
            "T1_DAG_AND_PATH_SAFETY".to_string(),
            "T2_BOTTOM_UP_MERKLE_SPINE_FRAME".to_string(),
            "T3_RECURSIVE_THREE_WAY_MERGE".to_string(),
            "T4_OP_RESTORE_EXACT_INVERSE".to_string(),
        ];
        for inv in &invariant_ids {
            if !raw.contains(inv) {
                return Err(format!("missing required invariant {inv} in Spec IR"));
            }
        }
        if max_recursion_depth == 0 || reserved_segments.is_empty() || error_variants.len() < 8 {
            return Err("Spec IR validation failed: incomplete domain bounds".to_string());
        }
        Ok(Self {
            spec_id,
            version,
            target_msrv,
            max_recursion_depth,
            gitmodules_filename,
            absorbed_modules_dir,
            git_commit_mode,
            reserved_segments,
            invariant_ids,
            error_variants,
            lir,
        })
    }
}

fn find_key_tail<'a>(src: &'a str, key: &str) -> Result<&'a str, String> {
    let needle = format!("\"{key}\"");
    let idx = src
        .find(&needle)
        .ok_or_else(|| format!("missing key `{key}` in Spec IR"))?;
    let after_key = &src[idx + needle.len()..];
    let colon = after_key
        .find(':')
        .ok_or_else(|| format!("malformed key `{key}`"))?;
    Ok(after_key[colon + 1..].trim_start())
}

fn extract_str(src: &str, key: &str) -> Result<String, String> {
    let tail = find_key_tail(src, key)?;
    if !tail.starts_with('"') {
        return Err(format!("expected string for `{key}`"));
    }
    let rest = &tail[1..];
    let end = rest
        .find('"')
        .ok_or_else(|| format!("unterminated string for `{key}`"))?;
    Ok(rest[..end].to_string())
}

fn extract_usize(src: &str, key: &str) -> Result<usize, String> {
    let tail = find_key_tail(src, key)?;
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits
        .parse::<usize>()
        .map_err(|e| format!("invalid usize for `{key}`: {e}"))
}

fn extract_str_array(src: &str, key: &str) -> Result<Vec<String>, String> {
    let tail = find_key_tail(src, key)?;
    if !tail.starts_with('[') {
        return Err(format!("expected array for `{key}`"));
    }
    let end = tail
        .find(']')
        .ok_or_else(|| format!("unterminated array for `{key}`"))?;
    let inner = &tail[1..end];
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut s = String::new();
            for ch in chars.by_ref() {
                if ch == '"' {
                    break;
                }
                s.push(ch);
            }
            out.push(s);
        }
    }
    Ok(out)
}
