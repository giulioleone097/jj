//! Zero-dependency LIR (Leone Intermediate Representation) JSON AST parser and
//! multi-target lowering passes (LIR AST -> Rust, Z3 SMT-LIB2, Lean 4, Verus).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Clone, Debug)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

impl JsonVal {
    pub fn parse(src: &str) -> Result<Self, String> {
        let mut p = JsonParser {
            bytes: src.as_bytes(),
            pos: 0,
        };
        let v = p.parse_val()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing bytes in LIR JSON at byte {}", p.pos));
        }
        Ok(v)
    }

    pub fn as_obj(&self) -> Result<&BTreeMap<String, JsonVal>, String> {
        match self {
            Self::Obj(m) => Ok(m),
            _ => Err("expected JSON object in LIR AST".to_string()),
        }
    }

    pub fn as_arr(&self) -> Result<&[JsonVal], String> {
        match self {
            Self::Arr(a) => Ok(a),
            _ => Err("expected JSON array in LIR AST".to_string()),
        }
    }

    pub fn as_str(&self) -> Result<&str, String> {
        match self {
            Self::Str(s) => Ok(s),
            _ => Err("expected JSON string in LIR AST".to_string()),
        }
    }

    pub fn as_bool(&self) -> Result<bool, String> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err("expected JSON bool in LIR AST".to_string()),
        }
    }

    pub fn as_i64(&self) -> Result<i64, String> {
        match self {
            Self::Int(n) => Ok(*n),
            _ => Err("expected JSON integer in LIR AST".to_string()),
        }
    }

    pub fn get<'a>(&'a self, key: &str) -> Result<&'a JsonVal, String> {
        self.as_obj()?
            .get(key)
            .ok_or_else(|| format!("missing required LIR AST field `{key}`"))
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        match self.peek() {
            Some(b'{') => self.parse_obj(),
            Some(b'[') => self.parse_arr(),
            Some(b'"') => self.parse_str().map(JsonVal::Str),
            Some(b't') => self.expect_kw(b"true", JsonVal::Bool(true)),
            Some(b'f') => self.expect_kw(b"false", JsonVal::Bool(false)),
            Some(b'n') => self.expect_kw(b"null", JsonVal::Null),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.parse_int(),
            other => Err(format!("unexpected token {other:?} at byte {}", self.pos)),
        }
    }

    fn expect_kw(&mut self, kw: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        self.skip_ws();
        if self.bytes.get(self.pos..self.pos + kw.len()) == Some(kw) {
            self.pos += kw.len();
            Ok(val)
        } else {
            Err(format!("invalid keyword at byte {}", self.pos))
        }
    }

    fn parse_int(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        let n = s.parse::<i64>().map_err(|e| e.to_string())?;
        Ok(JsonVal::Int(n))
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("expected `\"` at byte {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or("unterminated escape in JSON string")?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    other => return Err(format!("unsupported JSON escape \\{}", other as char)),
                }
            } else {
                // Handle UTF-8 multi-byte sequences cleanly
                let start = self.pos - 1;
                let rest = &self.bytes[start..];
                let ch = std::str::from_utf8(rest)
                    .map_err(|e| e.to_string())?
                    .chars()
                    .next()
                    .unwrap();
                self.pos = start + ch.len_utf8();
                out.push(ch);
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        self.pos += 1; // '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                other => return Err(format!("expected `,` or `]`, got {other:?} at {}", self.pos)),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            let k = self.parse_str()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(format!("expected `:` after key `{k}` at {}", self.pos));
            }
            self.pos += 1;
            let v = self.parse_val()?;
            map.insert(k, v);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                other => return Err(format!("expected `,` or `}}`, got {other:?} at {}", self.pos)),
            }
        }
    }
}

/// Canonical parsed LIR AST module.
#[derive(Clone, Debug)]
pub struct LirModule {
    pub root: JsonVal,
    pub reserved_segments: Vec<String>,
}

impl LirModule {
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read LIR AST {}: {e}", path.display()))?;
        let root = JsonVal::parse(&raw)?;
        let segs_val = root.get("constants")?.get("reserved_segments")?.as_arr()?;
        let mut reserved_segments = Vec::with_capacity(segs_val.len());
        for s in segs_val {
            reserved_segments.push(s.as_str()?.to_string());
        }
        // Validate ADTs and kernels exist and are non-empty
        if root.get("adts")?.as_arr()?.is_empty() || root.get("kernels")?.as_arr()?.len() < 6 {
            return Err("LIR AST validation failed: expected >= 1 ADT and >= 6 kernel ASTs".to_string());
        }
        Ok(Self {
            root,
            reserved_segments,
        })
    }

    /// Lowers a specific named LIR ADT node to idiomatic Rust source code.
    pub fn lower_adt_to_rust(&self, adt_name: &str) -> Result<String, String> {
        for adt in self.root.get("adts")?.as_arr()? {
            if adt.get("name")?.as_str()? == adt_name {
                return render_rust_adt(adt);
            }
        }
        Err(format!("ADT `{adt_name}` not found in LIR AST"))
    }

    /// Lowers a specific named LIR kernel AST to idiomatic Rust source code.
    pub fn lower_kernel_to_rust(&self, fn_name: &str) -> Result<String, String> {
        for k in self.root.get("kernels")?.as_arr()? {
            if k.get("name")?.as_str()? == fn_name {
                return render_rust_fn(k, &self.reserved_segments);
            }
        }
        Err(format!("Kernel `{fn_name}` not found in LIR AST"))
    }

    /// Lowers LIR ADTs (`EntryVal`, `Merge3`) and pure functional kernels (`spec_reserved`, `merge3`)
    /// directly to Z3 SMT-LIB2 declarations (`declare-datatypes` and `define-fun`).
    pub fn lower_to_z3_smt2(&self) -> Result<(String, String), String> {
        // 1. Lower `spec_reserved` directly from `constants.reserved_segments`
        let mut disj = Vec::new();
        for seg in &self.reserved_segments {
            disj.push(format!("(= s \"{seg}\")"));
        }
        disj.push("(str.contains s \"/\")".to_string());
        disj.push("(str.contains s \"\\u{00}\")".to_string());
        let z3_reserved = format!(
            "(define-fun spec_reserved ((s String)) Bool\n  (or {}))",
            disj.join(" ")
        );

        // 2. Lower `AlgebraicEntryToken` and `AlgebraicMerge3` ADTs + `evaluate_three_way_merge` AST to Z3
        let mut z3_merge_block = String::new();
        for adt in self.root.get("adts")?.as_arr()? {
            if let Ok(JsonVal::Str(sort_name)) = adt.get("smt_sort") {
                z3_merge_block.push_str(&format!("(declare-datatypes (({sort_name} 0)) (\n  ("));
                let mut ctors = Vec::new();
                for v in adt.get("variants")?.as_arr()? {
                    let sname = v.get("smt_name")?.as_str()?;
                    if let Ok(sfields) = v.get("smt_fields") {
                        let mut fparts = Vec::new();
                        for pair in sfields.as_arr()? {
                            let arr = pair.as_arr()?;
                            fparts.push(format!("({} {})", arr[0].as_str()?, arr[1].as_str()?));
                        }
                        ctors.push(format!("({sname} {})", fparts.join(" ")));
                    } else {
                        ctors.push(format!("({sname})"));
                    }
                }
                z3_merge_block.push_str(&ctors.join("\n   "));
                z3_merge_block.push_str(")))\n\n");
            }
        }

        // Lower `evaluate_three_way_merge` expression tree directly to SMT-LIB2 `(define-fun merge3 ...)`
        for k in self.root.get("kernels")?.as_arr()? {
            if k.get("name")?.as_str()? == "evaluate_three_way_merge" {
                let body_arr = k.get("body")?.as_arr()?;
                let expr = body_arr[0].get("expr")?;
                let smt_expr = lower_expr_to_smt2(expr)?;
                z3_merge_block.push_str(&format!(
                    "(define-fun merge3 ((base EntryVal) (left EntryVal) (right EntryVal)) Merge3\n  {smt_expr})\n"
                ));
            }
        }

        Ok((z3_reserved, z3_merge_block))
    }
}

fn render_doc_lines(doc: &str, indent: &str) -> String {
    let mut out = String::new();
    for line in doc.lines() {
        if line.is_empty() {
            out.push_str(&format!("{indent}///\n"));
        } else {
            out.push_str(&format!("{indent}/// {line}\n"));
        }
    }
    out
}

fn render_rust_adt(adt: &JsonVal) -> Result<String, String> {
    let name = adt.get("name")?.as_str()?;
    let doc = adt.get("doc")?.as_str()?;
    let tparams: Vec<&str> = adt
        .get("type_params")?
        .as_arr()?
        .iter()
        .map(|v| v.as_str())
        .collect::<Result<_, _>>()?;
    let generics = if tparams.is_empty() {
        String::new()
    } else {
        format!("<{}>", tparams.join(", "))
    };

    let mut out = String::new();
    out.push_str(&render_doc_lines(doc, ""));
    out.push_str("#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n");
    out.push_str(&format!("pub enum {name}{generics} {{\n"));
    for v in adt.get("variants")?.as_arr()? {
        let vname = v.get("name")?.as_str()?;
        let vdoc = v.get("doc")?.as_str()?;
        out.push_str(&render_doc_lines(vdoc, "    "));
        match v.get("kind")?.as_str()? {
            "unit" => out.push_str(&format!("    {vname},\n")),
            "tuple" => {
                let fields: Vec<&str> = v
                    .get("fields")?
                    .as_arr()?
                    .iter()
                    .map(|f| f.as_str())
                    .collect::<Result<_, _>>()?;
                out.push_str(&format!("    {vname}({}),\n", fields.join(", ")));
            }
            "struct" => {
                out.push_str(&format!("    {vname} {{\n"));
                for f in v.get("fields")?.as_arr()? {
                    let fdoc = f.get("doc")?.as_str()?;
                    let fname = f.get("name")?.as_str()?;
                    let fty = f.get("ty")?.as_str()?;
                    out.push_str(&render_doc_lines(fdoc, "        "));
                    out.push_str(&format!("        {fname}: {fty},\n"));
                }
                out.push_str("    },\n");
            }
            other => return Err(format!("unknown LIR ADT variant kind `{other}`")),
        }
    }
    out.push_str("}\n");
    Ok(out)
}

fn render_rust_fn(k: &JsonVal, reserved_segments: &[String]) -> Result<String, String> {
    let name = k.get("name")?.as_str()?;
    let doc = k.get("doc")?.as_str()?;
    let is_const = k.get("is_const")?.as_bool()?;
    let tparams: Vec<&str> = k
        .get("type_params")?
        .as_arr()?
        .iter()
        .map(|v| v.as_str())
        .collect::<Result<_, _>>()?;
    let generics = if tparams.is_empty() {
        String::new()
    } else {
        format!("<{}>", tparams.join(", "))
    };
    let mut params = Vec::new();
    for p in k.get("params")?.as_arr()? {
        params.push(format!("{}: {}", p.get("name")?.as_str()?, p.get("ty")?.as_str()?));
    }
    let ret = k.get("ret")?.as_str()?;
    let const_kw = if is_const { "const " } else { "" };

    let mut out = String::new();
    out.push_str(&render_doc_lines(doc, ""));
    out.push_str(&format!(
        "pub {const_kw}fn {name}{generics}({}) -> {ret} {{\n",
        params.join(", ")
    ));
    for st in k.get("body")?.as_arr()? {
        out.push_str(&lower_stmt_to_rust(st, "    ", reserved_segments)?);
    }
    out.push_str("}\n");
    Ok(out)
}

fn lower_stmt_to_rust(
    st: &JsonVal,
    indent: &str,
    reserved_segments: &[String],
) -> Result<String, String> {
    match st.get("stmt")?.as_str()? {
        "let" => {
            let mut_kw = if st.get("mutable")?.as_bool()? { "mut " } else { "" };
            let name = st.get("name")?.as_str()?;
            let val = lower_expr_to_rust(st.get("value")?, indent, reserved_segments)?;
            Ok(format!("{indent}let {mut_kw}{name} = {val};\n"))
        }
        "assign" => {
            let target = st.get("target")?.as_str()?;
            let val = lower_expr_to_rust(st.get("value")?, indent, reserved_segments)?;
            Ok(format!("{indent}{target} = {val};\n"))
        }
        "add_assign" => {
            let target = st.get("target")?.as_str()?;
            let val = lower_expr_to_rust(st.get("value")?, indent, reserved_segments)?;
            Ok(format!("{indent}{target} += {val};\n"))
        }
        "return" => {
            let mut prefix = String::new();
            if let Ok(JsonVal::Str(c)) = st.get("comment") {
                prefix.push_str(&format!("{indent}// {c}\n"));
            }
            let val = lower_expr_to_rust(st.get("value")?, indent, reserved_segments)?;
            Ok(format!("{prefix}{indent}return {val};\n"))
        }
        "expr" => {
            let val = lower_expr_to_rust(st.get("expr")?, indent, reserved_segments)?;
            Ok(format!("{indent}{val}\n"))
        }
        "if" => {
            let cond = lower_expr_to_rust(st.get("cond")?, indent, reserved_segments)?;
            let next_ind = format!("{indent}    ");
            let mut out = format!("{indent}if {cond} {{\n");
            for s in st.get("then")?.as_arr()? {
                out.push_str(&lower_stmt_to_rust(s, &next_ind, reserved_segments)?);
            }
            let else_arr = st.get("else")?.as_arr()?;
            if else_arr.is_empty() {
                out.push_str(&format!("{indent}}}\n"));
            } else {
                out.push_str(&format!("{indent}}} else {{\n"));
                for s in else_arr {
                    out.push_str(&lower_stmt_to_rust(s, &next_ind, reserved_segments)?);
                }
                out.push_str(&format!("{indent}}}\n"));
            }
            Ok(out)
        }
        "while" => {
            let cond = lower_expr_to_rust(st.get("cond")?, indent, reserved_segments)?;
            let next_ind = format!("{indent}    ");
            let mut out = format!("{indent}while {cond} {{\n");
            for s in st.get("body")?.as_arr()? {
                out.push_str(&lower_stmt_to_rust(s, &next_ind, reserved_segments)?);
            }
            out.push_str(&format!("{indent}}}\n"));
            Ok(out)
        }
        other => Err(format!("unsupported LIR statement `{other}`")),
    }
}

fn lower_expr_to_rust(
    ex: &JsonVal,
    indent: &str,
    reserved_segments: &[String],
) -> Result<String, String> {
    match ex.get("op")?.as_str()? {
        "var" => Ok(ex.get("name")?.as_str()?.to_string()),
        "int" => Ok(ex.get("value")?.as_i64()?.to_string()),
        "usize" => Ok(format!("{}usize", ex.get("value")?.as_i64()?)),
        "bool" => Ok(ex.get("value")?.as_bool()?.to_string()),
        "byte_char" => {
            let s = ex.get("value")?.as_str()?;
            if s == "\\" {
                Ok("b'\\\\'".to_string())
            } else {
                Ok(format!("b'{s}'"))
            }
        }
        "matches_bytes" => {
            let target = lower_expr_to_rust(ex.get("target")?, indent, reserved_segments)?;
            let pats: Vec<String> = reserved_segments
                .iter()
                .map(|s| format!("b\"{s}\""))
                .collect();
            Ok(format!("matches!({target}, {})", pats.join(" | ")))
        }
        "slice_len" => {
            let sl = lower_expr_to_rust(ex.get("slice")?, indent, reserved_segments)?;
            Ok(format!("{sl}.len()"))
        }
        "slice_is_empty" => {
            let sl = lower_expr_to_rust(ex.get("slice")?, indent, reserved_segments)?;
            Ok(format!("{sl}.is_empty()"))
        }
        "index" => {
            let b = lower_expr_to_rust(ex.get("base")?, indent, reserved_segments)?;
            let idx = lower_expr_to_rust(ex.get("idx")?, indent, reserved_segments)?;
            Ok(format!("{b}[{idx}]"))
        }
        "subslice" => {
            let b = lower_expr_to_rust(ex.get("base")?, indent, reserved_segments)?;
            let st = lower_expr_to_rust(ex.get("start")?, indent, reserved_segments)?;
            let en = lower_expr_to_rust(ex.get("end")?, indent, reserved_segments)?;
            Ok(format!("&{b}[{st}..{en}]"))
        }
        "tuple_idx" => {
            let b = lower_expr_to_rust(ex.get("base")?, indent, reserved_segments)?;
            let f = ex.get("field")?.as_i64()?;
            Ok(format!("{b}.{f}"))
        }
        "bin" => {
            let kind = ex.get("kind")?.as_str()?;
            let l = lower_expr_to_rust(ex.get("lhs")?, indent, reserved_segments)?;
            let r = lower_expr_to_rust(ex.get("rhs")?, indent, reserved_segments)?;
            Ok(format!("{l} {kind} {r}"))
        }
        "or_chain" => {
            let mut parts = Vec::new();
            for a in ex.get("args")?.as_arr()? {
                parts.push(lower_expr_to_rust(a, indent, reserved_segments)?);
            }
            Ok(parts.join(" || "))
        }
        "call" => {
            let func = ex.get("func")?.as_str()?;
            let mut args = Vec::new();
            for a in ex.get("args")?.as_arr()? {
                args.push(lower_expr_to_rust(a, indent, reserved_segments)?);
            }
            Ok(format!("{func}({})", args.join(", ")))
        }
        "clone" => {
            let t = lower_expr_to_rust(ex.get("target")?, indent, reserved_segments)?;
            Ok(format!("{t}.clone()"))
        }
        "unit_ctor" => Ok(format!(
            "{}::{}",
            ex.get("ty")?.as_str()?,
            ex.get("variant")?.as_str()?
        )),
        "tuple_ctor" => {
            let mut args = Vec::new();
            for a in ex.get("args")?.as_arr()? {
                args.push(lower_expr_to_rust(a, indent, reserved_segments)?);
            }
            Ok(format!(
                "{}::{}({})",
                ex.get("ty")?.as_str()?,
                ex.get("variant")?.as_str()?,
                args.join(", ")
            ))
        }
        "struct_ctor" => {
            let mut fields = Vec::new();
            for pair in ex.get("fields")?.as_arr()? {
                let arr = pair.as_arr()?;
                let fname = arr[0].as_str()?;
                let fval = lower_expr_to_rust(&arr[1], indent, reserved_segments)?;
                fields.push(format!("{fname}: {fval}"));
            }
            Ok(format!(
                "{}::{} {{ {} }}",
                ex.get("ty")?.as_str()?,
                ex.get("variant")?.as_str()?,
                fields.join(", ")
            ))
        }
        "tuple" => {
            let mut items = Vec::new();
            for it in ex.get("items")?.as_arr()? {
                items.push(lower_expr_to_rust(it, indent, reserved_segments)?);
            }
            Ok(format!("({})", items.join(", ")))
        }
        "err" => {
            let v = lower_expr_to_rust(ex.get("value")?, indent, reserved_segments)?;
            Ok(format!("Err({v})"))
        }
        "ok_unit" => Ok("Ok(())".to_string()),
        "if_expr" => {
            let c = lower_expr_to_rust(ex.get("cond")?, indent, reserved_segments)?;
            let t = lower_expr_to_rust(ex.get("then")?, indent, reserved_segments)?;
            let el_node = ex.get("else")?;
            if el_node.get("op")?.as_str()? == "if_expr" {
                let el_rendered = lower_expr_to_rust(el_node, indent, reserved_segments)?;
                Ok(format!("if {c} {{ {t} }} else {el_rendered}"))
            } else {
                let el = lower_expr_to_rust(el_node, indent, reserved_segments)?;
                Ok(format!("if {c} {{ {t} }} else {{ {el} }}"))
            }
        }
        other => Err(format!("unsupported LIR expression op `{other}`")),
    }
}

fn lower_expr_to_smt2(ex: &JsonVal) -> Result<String, String> {
    match ex.get("op")?.as_str()? {
        "var" => Ok(ex.get("name")?.as_str()?.to_string()),
        "clone" => lower_expr_to_smt2(ex.get("target")?),
        "bin" => {
            let kind = ex.get("kind")?.as_str()?;
            let l = lower_expr_to_smt2(ex.get("lhs")?)?;
            let r = lower_expr_to_smt2(ex.get("rhs")?)?;
            let smt_op = match kind {
                "==" => "=",
                "||" => "or",
                "&&" => "and",
                other => return Err(format!("unsupported SMT binary op `{other}`")),
            };
            Ok(format!("({smt_op} {l} {r})"))
        }
        "tuple_ctor" => {
            let v = ex.get("variant")?.as_str()?;
            let mut args = Vec::new();
            for a in ex.get("args")?.as_arr()? {
                args.push(lower_expr_to_smt2(a)?);
            }
            Ok(format!("({v} {})", args.join(" ")))
        }
        "struct_ctor" => {
            let v = ex.get("variant")?.as_str()?;
            let mut args = Vec::new();
            for pair in ex.get("fields")?.as_arr()? {
                let arr = pair.as_arr()?;
                args.push(lower_expr_to_smt2(&arr[1])?);
            }
            Ok(format!("({v} {})", args.join(" ")))
        }
        "if_expr" => {
            let c = lower_expr_to_smt2(ex.get("cond")?)?;
            let t = lower_expr_to_smt2(ex.get("then")?)?;
            let e = lower_expr_to_smt2(ex.get("else")?)?;
            Ok(format!("(ite {c} {t} {e})"))
        }
        other => Err(format!("unsupported SMT lowering op `{other}`")),
    }
}
