//! Inspect parsed Rust syntax rather than matching source lines or comments.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use syn::{
    UseTree,
    spanned::Spanned,
    visit::{self, Visit},
};
use walkdir::WalkDir;
#[derive(Serialize, Debug, Clone)]
pub(super) struct Function {
    pub path: String,
    pub name: String,
    pub first: usize,
    pub last: usize,
    pub complexity: usize,
}
#[derive(Default)]
struct Scan {
    path: String,
    functions: Vec<Function>,
    current: Option<usize>,
    imports: BTreeSet<String>,
    unsafe_sites: usize,
    problems: Vec<String>,
}
fn tests(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || a.path().is_ident("cfg")
                && a.meta
                    .require_list()
                    .is_ok_and(|l| l.tokens.to_string() == "test")
    })
}
fn collect(tree: &UseTree, set: &mut BTreeSet<String>) {
    match tree {
        UseTree::Name(n) => {
            set.insert(n.ident.to_string());
        }
        UseTree::Rename(n) => {
            set.insert(n.ident.to_string());
        }
        UseTree::Path(p) => {
            set.insert(p.ident.to_string());
        }
        UseTree::Group(g) => {
            for t in &g.items {
                collect(t, set)
            }
        }
        UseTree::Glob(_) => {}
    }
}
impl Scan {
    fn problem(&mut self, s: &str) {
        self.problems.push(format!("{}: {s}", self.path))
    }
    fn function(&mut self, sig: &syn::Signature, body: &syn::Block) {
        if sig.unsafety.is_some() {
            self.unsafe_sites += 1
        }
        let outer = self.current.replace(self.functions.len());
        self.functions.push(Function {
            path: self.path.clone(),
            name: sig.ident.to_string(),
            first: sig.span().start().line,
            last: body.span().end().line,
            complexity: 1,
        });
        self.visit_block(body);
        self.current = outer;
    }
}
impl<'a> Visit<'a> for Scan {
    fn visit_item_mod(&mut self, node: &'a syn::ItemMod) {
        if !tests(&node.attrs) && node.ident != "tests" {
            visit::visit_item_mod(self, node)
        }
    }
    fn visit_item_fn(&mut self, node: &'a syn::ItemFn) {
        if !tests(&node.attrs) {
            self.function(&node.sig, &node.block)
        }
    }
    fn visit_impl_item_fn(&mut self, node: &'a syn::ImplItemFn) {
        if !tests(&node.attrs) {
            self.function(&node.sig, &node.block)
        }
    }
    fn visit_expr(&mut self, e: &'a syn::Expr) {
        use syn::Expr::*;
        let points = match e {
            If(_) | While(_) | ForLoop(_) | Loop(_) => 1,
            Match(m) => {
                m.arms.len().saturating_sub(1) + m.arms.iter().filter(|a| a.guard.is_some()).count()
            }
            Binary(b) if matches!(b.op, syn::BinOp::And(_) | syn::BinOp::Or(_)) => 1,
            Unsafe(_) => {
                self.unsafe_sites += 1;
                0
            }
            _ => 0,
        };
        if let Some(i) = self.current {
            self.functions[i].complexity += points
        }
        visit::visit_expr(self, e);
    }
    fn visit_item_static(&mut self, node: &'a syn::ItemStatic) {
        if matches!(node.mutability, syn::StaticMutability::Mut(_)) {
            self.problem("mutable static")
        }
        visit::visit_item_static(self, node);
    }
    fn visit_item_impl(&mut self, node: &'a syn::ItemImpl) {
        if node.unsafety.is_some() {
            self.unsafe_sites += 1
        }
        visit::visit_item_impl(self, node);
    }
    fn visit_item_use(&mut self, node: &'a syn::ItemUse) {
        if let UseTree::Path(p) = &node.tree
            && p.ident == "crate"
        {
            collect(&p.tree, &mut self.imports)
        }
    }
    fn visit_path(&mut self, path: &'a syn::Path) {
        if path.segments.len() > 1 && path.segments[0].ident == "crate" {
            self.imports.insert(path.segments[1].ident.to_string());
        }
        visit::visit_path(self, path);
    }
    fn visit_lit_str(&mut self, s: &'a syn::LitStr) {
        if core_dependencies(&self.path).is_some()
            && matches!(
                s.value().to_ascii_lowercase().as_str(),
                "openai" | "claude" | "anthropic" | "gemini" | "deepseek" | "mistral"
            )
        {
            self.problem("provider names belong to routing, adapters or configuration")
        }
    }
}
fn core_dependencies(path: &str) -> Option<&'static [&'static str]> {
    Some(match path {
        "src/util.rs" => &[],
        "src/config.rs" | "src/events.rs" => &["util"],
        "src/board.rs" | "src/workspace.rs" => &["events", "util"],
        "src/policy.rs" => &["events", "config", "util"],
        "src/process.rs" => &["config", "util"],
        _ => return None,
    })
}
fn inspect(path: &str, text: &str) -> Result<Scan> {
    let mut s = Scan {
        path: path.into(),
        ..Scan::default()
    };
    s.visit_file(&syn::parse_file(text).with_context(|| format!("Parse {path}"))?);
    if let Some(permitted) = core_dependencies(path) {
        for dep in &s.imports {
            if !matches!(dep.as_str(), "Json" | "Result" | "VERSION")
                && !permitted.contains(&dep.as_str())
            {
                s.problems
                    .push(format!("{path}: unapproved dependency on {dep}"))
            }
        }
    }
    if s.unsafe_sites
        > usize::from(matches!(
            path,
            "src/util.rs" | "src/desktop.rs" | "src/desktop/windows.rs" | "src/process.rs"
        ))
    {
        s.problem("unexpected unsafe code")
    }
    Ok(s)
}
#[derive(Default)]
struct Duplicates(BTreeMap<String, (String, usize)>);
impl Duplicates {
    fn add(&mut self, path: &str, text: &str) -> Option<String> {
        let lines: Vec<_> = text
            .lines()
            .enumerate()
            .filter_map(|(n, s)| {
                let s = s.trim();
                (s.len() >= 4 && !s.starts_with("//")).then_some((n + 1, s))
            })
            .collect();
        for block in lines.windows(22) {
            let key = block.iter().map(|(_, s)| *s).collect::<Vec<_>>().join("\n");
            if key.len() < 700 {
                continue;
            }
            if let Some((p, l)) = self.0.get(&key)
                && (p != path || l + 22 <= block[0].0)
            {
                return Some(format!("Duplicate block {path}:{} and {p}:{l}", block[0].0));
            }
            self.0
                .entry(key)
                .or_insert_with(|| (path.to_owned(), block[0].0));
        }
        None
    }
}
pub(super) fn scan(dir: &Path) -> Result<Vec<Function>> {
    let mut funcs = vec![];
    let mut problems = vec![];
    let mut deps = BTreeMap::new();
    let mut duplicates = Duplicates::default();
    for top in ["src", "browser/src"] {
        for entry in WalkDir::new(top).sort_by_file_name() {
            let entry = entry?;
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path().to_string_lossy().replace('\\', "/");
            ensure!(path.ends_with(".rs"), "Non-Rust source in {path}");
            if path.ends_with("/tests.rs") || path.ends_with("/testutil.rs") {
                continue;
            }
            let text = fs::read_to_string(entry.path())?;
            let mut s = inspect(&path, &text)?;
            if let Some(error) = duplicates.add(&path, &text) {
                problems.push(error)
            }
            deps.insert(path, s.imports);
            funcs.append(&mut s.functions);
            problems.append(&mut s.problems);
        }
    }
    for lock in ["Cargo.lock", "browser/Cargo.lock"] {
        let data = fs::read_to_string(lock)?;
        ensure!(
            !data.lines().any(|l| matches!(
                l,
                r#"name = "pyo3""# | r#"name = "cpython""# | r#"name = "pyo3-ffi""#
            )),
            "Interpreter dependency in {lock}"
        );
    }
    fs::write(
        dir.join("architecture.json"),
        serde_json::to_vec_pretty(&deps)?,
    )?;
    eprintln!(
        "{} modules and {} functions scanned",
        deps.len(),
        funcs.len()
    );
    ensure!(problems.is_empty(), "{}", problems.join("\n"));
    Ok(funcs)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imports_are_inspected_including_aliases_but_test_modules_are_excluded() -> Result<()> {
        let s = inspect(
            "src/board.rs",
            "use crate::{events::Log,web as http};fn f(){crate::providers::x();} #[cfg(test)] mod test {use crate::other;}",
        )?;
        assert_eq!(s.problems.len(), 2);
        assert!(!s.imports.contains("other"));
        Ok(())
    }
    #[test]
    fn visits_decisions_and_reports_new_unsafe_code() -> Result<()> {
        let s = inspect(
            "src/abc.rs",
            "fn f(a:bool,b:bool){ if a && b {unsafe{call();}}} static mut X:u32=0;",
        )?;
        assert_eq!(s.functions[0].complexity, 3);
        assert_eq!(s.problems.len(), 2);
        Ok(())
    }
    #[test]
    fn copied_blocks_must_be_substantial() {
        let text = (0..25)
            .map(|n| format!("let sample_{n}=call_some_function_with_arguments({n});\n"))
            .collect::<String>();
        let mut d = Duplicates::default();
        assert!(d.add("a", &text).is_none());
        assert!(d.add("b", &text).is_some());
        assert!(d.add("c", "short").is_none());
    }
}
