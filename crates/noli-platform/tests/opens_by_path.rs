//! Every open by path in the workspace's production code goes through
//! `noli_platform::fs` (`open_options`, `open`, `read`, `read_to_string` and
//! their `_async` forms). On Windows std's and Tokio's own opens pass no
//! quality-of-service flags, so a named pipe server reached through the path
//! (a link to `\\.\pipe\x` in a repository, a UNC path) could impersonate
//! Noli; the helpers only let it identify Noli.
//!
//! The sources are parsed, not matched line by line, so formatting and line
//! endings (a CRLF checkout on Windows) don't matter, `use` aliases are
//! resolved, and `cfg` attributes apply to exactly the item, statement or
//! expression they're on. Skipped:
//!
//! - test code: `#[cfg(test)]` and `#[test]` items, modules declared only for
//!   tests, and `tests/`, `examples/`, `benches/` and build scripts, which
//!   aren't walked;
//! - code compiled only for other platforms (`cfg(unix)`,
//!   `cfg(target_os = "linux")`, `cfg(not(windows))` and so on);
//! - crates that never run on Windows ([`SKIPPED_CRATES`]);
//! - vendored third-party crates ([`VENDORED_CRATES`]);
//! - the helpers themselves ([`HELPERS`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::visit::Visit;
use syn::{Attribute, Expr, Meta, Token};

/// Opens by path and what to use instead.
const DISALLOWED: &[(&str, &str)] = &[
    ("std::fs::File::open", "noli_platform::fs::open"),
    ("std::fs::File::options", "noli_platform::fs::open_options"),
    ("std::fs::OpenOptions::new", "noli_platform::fs::open_options"),
    ("std::fs::read", "noli_platform::fs::read"),
    ("std::fs::read_to_string", "noli_platform::fs::read_to_string"),
    ("tokio::fs::File::open", "noli_platform::fs::open_async"),
    ("tokio::fs::File::options", "tokio::fs::OpenOptions::from(noli_platform::fs::open_options())"),
    ("tokio::fs::OpenOptions::new", "tokio::fs::OpenOptions::from(noli_platform::fs::open_options())"),
    ("tokio::fs::read", "noli_platform::fs::read_async"),
    ("tokio::fs::read_to_string", "noli_platform::fs::read_to_string_async"),
];

/// Workspace members that never run on Windows.
const SKIPPED_CRATES: &[(&str, &str)] = &[
    ("crates/noli-client-mobile", "the iOS and Android client"),
    ("crates/noli-client-mobile/uniffi-bindgen", "a build tool for the mobile bindings"),
];

/// Vendored third-party workspace members, changed only by their audited
/// `NOLI-PATCHES.md`. Their opens take paths the caller supplies (wreq's
/// keylog file, its `multipart` file parts), which Noli never does.
const VENDORED_CRATES: &[&str] = &["vendor/btls-sys", "vendor/libz-sys", "vendor/wreq"];

/// Functions that implement the identification-only options themselves.
const HELPERS: &[(&str, &str)] = &[("crates/noli-platform/src/windows/mod.rs", "open_options")];

#[test]
fn opens_by_path_use_the_identification_only_helpers() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let mut findings = Vec::new();
    let mut walked = 0;
    for member in members(&workspace) {
        if SKIPPED_CRATES.iter().any(|(skipped, _)| *skipped == member) || VENDORED_CRATES.contains(&member.as_str()) {
            continue;
        }
        let src = workspace.join(&member).join("src");
        let mut roots: Vec<PathBuf> = ["lib.rs", "main.rs"].iter().map(|root| src.join(root)).filter(|root| root.is_file()).collect();
        if let Ok(entries) = std::fs::read_dir(src.join("bin")) {
            roots.extend(entries.map(|entry| entry.unwrap().path()).filter(|path| path.extension().is_some_and(|extension| extension == "rs")));
        }
        assert!(!roots.is_empty(), "{member} has no crate root");
        for root in roots {
            let directory = root.parent().unwrap().to_owned();
            walked += walk(&workspace, &root, &directory, &mut findings);
        }
    }
    assert!(walked > 100, "only {walked} files walked: the module walk is broken");
    assert!(findings.is_empty(), "opens by path that bypass noli_platform::fs:\n{}", findings.join("\n"));
}

/// The guard itself catches each form it is meant to: aliases, `cfg`
/// placement, macros, and CRLF line endings.
#[test]
fn the_guard_sees_through_aliases_cfg_macros_and_line_endings() {
    let source = "use std::fs;\r\n\
        use std::fs::File as StdFile;\r\n\
        use tokio::fs::read_to_string;\r\n\
        #[cfg(unix)]\r\n\
        fn unix_only() { std::fs::read(\"a\"); }\r\n\
        fn windows_too() {\r\n\
            #[cfg(unix)]\r\n\
            let a = fs::read(\"unix\");\r\n\
            let b = fs::read(\"both\");\r\n\
            let c = StdFile::open(\"both\");\r\n\
            let d = format!(\"{:?}\", std::fs::OpenOptions::new());\r\n\
            let e = read_to_string(\"both\");\r\n\
            let f = noli_platform::fs::read(\"fine\");\r\n\
            tokio::select! { x = tokio::fs::read(\"both\") => {} }\r\n\
        }\r\n\
        #[cfg(all(test, windows))]\r\n\
        fn test_only() { std::fs::read(\"a\"); }\r\n\
        #[cfg(test)]\r\n\
        mod tests { fn t() { std::fs::read(\"a\"); } }\r\n";
    let file = syn::parse_file(source).unwrap();
    let mut findings = Vec::new();
    let mut visitor = Visitor::new(Path::new("/w"), Path::new("/w/x.rs"), Path::new("/w"), &file, &mut findings);
    visitor.visit_file(&file);
    let found: Vec<_> = findings.iter().map(|finding| finding.split(": `").nth(1).unwrap().split('`').next().unwrap().to_owned()).collect();
    assert_eq!(
        found,
        ["std::fs::read", "std::fs::File::open", "std::fs::OpenOptions::new", "tokio::fs::read_to_string", "tokio::fs::read"],
        "{findings:#?}"
    );
}

/// The workspace members, from the root manifest.
fn members(workspace: &Path) -> Vec<String> {
    let manifest = std::fs::read_to_string(workspace.join("Cargo.toml")).unwrap();
    let list = manifest.split("members = [").nth(1).unwrap().split(']').next().unwrap();
    list.split(',').map(|member| member.trim().trim_matches('"').to_owned()).filter(|member| !member.is_empty()).collect()
}

/// Checks `file` and the modules it declares; returns how many files that was.
fn walk(workspace: &Path, file: &Path, module_directory: &Path, findings: &mut Vec<String>) -> usize {
    let source = std::fs::read_to_string(file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let parsed = syn::parse_file(&source).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let mut visitor = Visitor::new(workspace, file, module_directory, &parsed, findings);
    visitor.visit_file(&parsed);
    let children = std::mem::take(&mut visitor.children);
    1 + children.into_iter().map(|(child, directory)| walk(workspace, &child, &directory, findings)).sum::<usize>()
}

struct Visitor<'a> {
    workspace: &'a Path,
    file: &'a Path,
    /// Where `mod name;` looks for `name.rs`, inline modules included.
    module_directory: PathBuf,
    inline_depth: usize,
    aliases: HashMap<String, Vec<String>>,
    functions: Vec<String>,
    children: Vec<(PathBuf, PathBuf)>,
    findings: &'a mut Vec<String>,
}

impl<'a> Visitor<'a> {
    fn new(workspace: &'a Path, file: &'a Path, module_directory: &Path, parsed: &syn::File, findings: &'a mut Vec<String>) -> Self {
        let mut uses = Uses::default();
        uses.visit_file(parsed);
        Self {
            workspace,
            file,
            module_directory: module_directory.to_owned(),
            inline_depth: 0,
            aliases: uses.aliases,
            functions: Vec::new(),
            children: Vec::new(),
            findings,
        }
    }

    fn relative(&self) -> String {
        self.file.strip_prefix(self.workspace).unwrap_or(self.file).to_string_lossy().replace('\\', "/")
    }

    fn check(&mut self, segments: Vec<String>, line: usize) {
        let Some((first, rest)) = segments.split_first() else { return };
        // A name the file binds more than once counts if any binding makes
        // the path an open.
        let mut candidates = vec![segments.join("::")];
        for target in self.aliases.get(first).into_iter().flatten() {
            candidates.push([target.as_str()].into_iter().chain(rest.iter().map(String::as_str)).collect::<Vec<_>>().join("::"));
        }
        let Some((path, instead)) = candidates.into_iter().find_map(|path| disallowed(&path).map(|instead| (path, instead))) else { return };
        let file = self.relative();
        let function = self.functions.last().cloned().unwrap_or_default();
        if HELPERS.iter().any(|(helper_file, helper)| *helper_file == file && *helper == function) {
            return;
        }
        self.findings.push(format!("{file}:{line}: `{path}`: use {instead}"));
    }

    fn child_module(&mut self, item: &syn::ItemMod) {
        let name = item.ident.to_string();
        let explicit = item.attrs.iter().find(|attr| attr.path().is_ident("path")).map(|attr| match &attr.meta {
            Meta::NameValue(value) => match &value.value {
                Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. }) => text.value(),
                _ => panic!("{}: unexpected #[path]", self.file.display()),
            },
            _ => panic!("{}: unexpected #[path]", self.file.display()),
        });
        let (file, directory) = match explicit {
            Some(path) => {
                // Relative to this file's directory, or within inline
                // modules to their directory. rustc treats the file as a
                // `mod.rs`: its own modules sit beside it.
                let base = if self.inline_depth == 0 { self.file.parent().unwrap().to_owned() } else { self.module_directory.clone() };
                let file = base.join(path);
                let directory = file.parent().unwrap().to_owned();
                (file, directory)
            }
            None => {
                let flat = self.module_directory.join(format!("{name}.rs"));
                if flat.is_file() {
                    (flat, self.module_directory.join(&name))
                } else {
                    (self.module_directory.join(&name).join("mod.rs"), self.module_directory.join(&name))
                }
            }
        };
        assert!(file.is_file(), "{}: module {name} not found at {}", self.file.display(), file.display());
        let directory = if file.file_name().is_some_and(|name| name == "mod.rs") { file.parent().unwrap().to_owned() } else { directory };
        self.children.push((file, directory));
    }
}

/// The helper to use instead of `path`, if it opens by path.
fn disallowed(path: &str) -> Option<&'static str> {
    let path = path.trim_start_matches("::");
    DISALLOWED.iter().find(|(open, _)| *open == path).map(|(_, instead)| *instead)
}

/// Whether an item, statement or expression with `attrs` can be part of a
/// Windows build that isn't a test.
fn compiled_for_windows(attrs: &[Attribute]) -> bool {
    attrs.iter().all(|attr| {
        if attr.path().is_ident("test") || attr.path().segments.last().is_some_and(|segment| segment.ident == "test") {
            return false;
        }
        if !attr.path().is_ident("cfg") {
            return true;
        }
        let meta: Meta = attr.parse_args().unwrap();
        cfg(&meta) != Some(false)
    })
}

/// A `cfg` predicate in a Windows build that isn't a test; `None` when it
/// depends on something else (a feature).
fn cfg(meta: &Meta) -> Option<bool> {
    match meta {
        Meta::Path(path) if path.is_ident("test") || path.is_ident("unix") => Some(false),
        Meta::Path(path) if path.is_ident("windows") => Some(true),
        Meta::Path(_) => None,
        Meta::NameValue(value) => {
            let Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. }) = &value.value else { return None };
            if value.path.is_ident("target_os") || value.path.is_ident("target_family") {
                Some(text.value() == "windows")
            } else if value.path.is_ident("target_vendor") && text.value() == "apple" {
                Some(false)
            } else {
                None
            }
        }
        Meta::List(list) => {
            let nested: Vec<Meta> = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated).unwrap().into_iter().collect();
            let values: Vec<Option<bool>> = nested.iter().map(cfg).collect();
            if list.path.is_ident("not") {
                values.first().copied().flatten().map(|value| !value)
            } else if list.path.is_ident("all") {
                if values.contains(&Some(false)) {
                    Some(false)
                } else if values.iter().all(|value| *value == Some(true)) {
                    Some(true)
                } else {
                    None
                }
            } else if list.path.is_ident("any") {
                if values.contains(&Some(true)) {
                    Some(true)
                } else if values.iter().all(|value| *value == Some(false)) {
                    Some(false)
                } else {
                    None
                }
            } else {
                None
            }
        }
    }
}

fn expr_attrs(expr: &Expr) -> &[Attribute] {
    match expr {
        Expr::Block(expr) => &expr.attrs,
        Expr::Call(expr) => &expr.attrs,
        Expr::MethodCall(expr) => &expr.attrs,
        Expr::Macro(expr) => &expr.attrs,
        Expr::If(expr) => &expr.attrs,
        Expr::Match(expr) => &expr.attrs,
        Expr::Unsafe(expr) => &expr.attrs,
        Expr::Assign(expr) => &expr.attrs,
        Expr::Return(expr) => &expr.attrs,
        Expr::Try(expr) => &expr.attrs,
        Expr::Await(expr) => &expr.attrs,
        Expr::Async(expr) => &expr.attrs,
        Expr::Closure(expr) => &expr.attrs,
        Expr::Path(expr) => &expr.attrs,
        Expr::Struct(expr) => &expr.attrs,
        Expr::Tuple(expr) => &expr.attrs,
        Expr::ForLoop(expr) => &expr.attrs,
        Expr::While(expr) => &expr.attrs,
        Expr::Loop(expr) => &expr.attrs,
        Expr::Let(expr) => &expr.attrs,
        _ => &[],
    }
}

impl<'ast> Visit<'ast> for Visitor<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs = match item {
            syn::Item::Const(item) => &item.attrs,
            syn::Item::Enum(item) => &item.attrs,
            syn::Item::Fn(item) => &item.attrs,
            syn::Item::Impl(item) => &item.attrs,
            syn::Item::Macro(item) => &item.attrs,
            syn::Item::Mod(item) => &item.attrs,
            syn::Item::Static(item) => &item.attrs,
            syn::Item::Struct(item) => &item.attrs,
            syn::Item::Trait(item) => &item.attrs,
            syn::Item::Use(item) => &item.attrs,
            _ => return syn::visit::visit_item(self, item),
        };
        if !compiled_for_windows(attrs) {
            return;
        }
        match item {
            syn::Item::Mod(module) => match &module.content {
                None => self.child_module(module),
                Some((_, items)) => {
                    let outer = self.module_directory.clone();
                    self.module_directory = outer.join(module.ident.to_string());
                    self.inline_depth += 1;
                    for item in items {
                        self.visit_item(item);
                    }
                    self.inline_depth -= 1;
                    self.module_directory = outer;
                }
            },
            syn::Item::Fn(function) => {
                self.functions.push(function.sig.ident.to_string());
                syn::visit::visit_item_fn(self, function);
                self.functions.pop();
            }
            _ => syn::visit::visit_item(self, item),
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        let syn::ImplItem::Fn(function) = item else { return syn::visit::visit_impl_item(self, item) };
        if compiled_for_windows(&function.attrs) {
            self.functions.push(function.sig.ident.to_string());
            syn::visit::visit_impl_item_fn(self, function);
            self.functions.pop();
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if let syn::TraitItem::Fn(function) = item
            && !compiled_for_windows(&function.attrs)
        {
            return;
        }
        syn::visit::visit_trait_item(self, item);
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        let attrs = match stmt {
            syn::Stmt::Local(local) => &local.attrs,
            syn::Stmt::Macro(mac) => &mac.attrs,
            syn::Stmt::Expr(expr, _) => expr_attrs(expr),
            syn::Stmt::Item(_) => &[][..],
        };
        if compiled_for_windows(attrs) {
            syn::visit::visit_stmt(self, stmt);
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if compiled_for_windows(expr_attrs(expr)) {
            syn::visit::visit_expr(self, expr);
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if compiled_for_windows(&arm.attrs) {
            syn::visit::visit_arm(self, arm);
        }
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        let segments = expr.path.segments.iter().map(|segment| segment.ident.to_string()).collect();
        let line = expr.path.segments.first().map(|segment| segment.ident.span().start().line).unwrap_or(0);
        self.check(segments, line);
        syn::visit::visit_expr_path(self, expr);
    }

    /// Macro arguments aren't parsed as Rust: every `a::b::c` in them is
    /// checked as a path.
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let mut paths = Vec::new();
        token_paths(mac.tokens.clone(), &mut paths);
        for (segments, line) in paths {
            self.check(segments, line);
        }
    }
}

/// Every `ident (:: ident)*` run in `tokens`, nested groups included.
fn token_paths(tokens: proc_macro2::TokenStream, paths: &mut Vec<(Vec<String>, usize)>) {
    use proc_macro2::TokenTree;
    let mut current: Vec<String> = Vec::new();
    let mut line = 0;
    let mut colons = 0;
    fn flush(paths: &mut Vec<(Vec<String>, usize)>, current: &mut Vec<String>, line: usize) {
        if !current.is_empty() {
            paths.push((std::mem::take(current), line));
        }
    }
    for token in tokens {
        match token {
            TokenTree::Ident(ident) if current.is_empty() || colons == 2 => {
                if current.is_empty() {
                    line = ident.span().start().line;
                }
                current.push(ident.to_string());
                colons = 0;
            }
            TokenTree::Punct(punct) if punct.as_char() == ':' && !current.is_empty() && colons < 2 => colons += 1,
            TokenTree::Group(group) => {
                flush(paths, &mut current, line);
                colons = 0;
                token_paths(group.stream(), paths);
            }
            TokenTree::Ident(ident) => {
                flush(paths, &mut current, line);
                line = ident.span().start().line;
                current.push(ident.to_string());
                colons = 0;
            }
            _ => {
                flush(paths, &mut current, line);
                colons = 0;
            }
        }
    }
    flush(paths, &mut current, line);
}

/// What each name a file's `use` declarations bind refers to.
#[derive(Default)]
struct Uses {
    aliases: HashMap<String, Vec<String>>,
}

impl Uses {
    fn record(&mut self, prefix: &[String], tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(path) => {
                let mut prefix = prefix.to_vec();
                prefix.push(path.ident.to_string());
                self.record(&prefix, &path.tree);
            }
            syn::UseTree::Name(name) if name.ident == "self" => {
                if let Some(last) = prefix.last() {
                    self.bind(last.clone(), prefix.join("::"));
                }
            }
            syn::UseTree::Name(name) => {
                let full = prefix.iter().cloned().chain([name.ident.to_string()]).collect::<Vec<_>>().join("::");
                self.bind(name.ident.to_string(), full);
            }
            syn::UseTree::Rename(rename) => {
                let target = if rename.ident == "self" { prefix.join("::") } else { prefix.iter().cloned().chain([rename.ident.to_string()]).collect::<Vec<_>>().join("::") };
                self.bind(rename.rename.to_string(), target);
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.record(prefix, tree);
                }
            }
            syn::UseTree::Glob(_) => {}
        }
    }

    fn bind(&mut self, name: String, target: String) {
        let targets = self.aliases.entry(name).or_default();
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
}

impl<'ast> Visit<'ast> for Uses {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if compiled_for_windows(&item.attrs) {
            self.record(&[], &item.tree);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if compiled_for_windows(&item.attrs) {
            syn::visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if compiled_for_windows(&item.attrs) {
            syn::visit::visit_item_fn(self, item);
        }
    }
}
