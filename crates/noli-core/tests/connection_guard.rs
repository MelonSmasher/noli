//! PERFORMANCE.md section 5, "Connection architecture": production code opens
//! a SQLite database only through its store's constructor, which applies the
//! store's settings (one writer, a read-only reader pool, checkpoints off the
//! writer). This parses every production source under `crates/*/src` with
//! `syn` and fails on a `Connection::open*` call, in code or inside a macro
//! invocation, outside the allowlist below. Test code may open connections
//! freely: `#[cfg(test)]` items, files declared by a `#[cfg(test)] mod name;`
//! (or `#[path]`), `*_tests.rs` files, and every file a test-only file
//! declares or `include!`s are skipped. Comments and string literals are
//! never read as code.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::Visit;

/// Every production `Connection::open*`, by file (relative to the workspace)
/// and enclosing function, with the reason it is allowed.
const ALLOWED: &[(&str, &str, &str)] = &[
    ("crates/noli-core/src/store.rs", "open", "Core's store constructor: the writer connection"),
    ("crates/noli-core/src/store.rs", "open_in_memory", "Core's in-memory constructor for tests and tools: one connection, no file, no WAL"),
    ("crates/noli-core/src/store.rs", "connect", "Core's reader pool: SQLITE_OPEN_READ_ONLY and query_only"),
    ("crates/noli-core/src/store.rs", "needs_migration", "migration-pending probe: read-only, before the store opens"),
    ("crates/noli-sqlite/src/lib.rs", "start", "the shared checkpoint connection (Core and Gateway): runs checkpoints off the writer"),
    ("crates/noli-gateway/src/ledger/store.rs", "open", "the Gateway store constructor: the writer connection"),
    ("crates/noli-gateway/src/ledger/store.rs", "connect", "the Gateway reader pool: SQLITE_OPEN_READ_ONLY and query_only"),
    ("crates/noli-gateway/src/ledger/store.rs", "needs_migration", "migration-pending probe: read-only, before the store opens"),
    ("crates/noli-core/src/forge_cache.rs", "open", "the forge resource cache, PERFORMANCE.md's listed exception (journal_mode=DELETE, disposable)"),
    ("crates/noli-server/src/diagnostics.rs", "gateway_rows", "diagnostics export: a read-only connection to the Gateway database"),
    ("crates/noli-server/src/omp_cleanup.rs", "run", "offline `omp-cleanup`: read-only, refuses to run unless the server is stopped (holds its lock)"),
    ("crates/noli-server/src/bundled_skills.rs", "seed_description_cache", "OMP's skill-description cache, PERFORMANCE.md's listed exception: OMP owns it; Noli seeds bundled hints with OMP's settings, compare-first"),
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Open {
    file: String,
    function: String,
}

#[test]
fn production_code_opens_sqlite_only_through_store_constructors() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let (scanned, opens) = scan_tree(&root);
    assert!(scanned > 100, "the scan found the workspace's sources: {scanned}");
    let unexpected: Vec<_> = opens.iter().filter(|open| !allowed(open)).collect();
    let used: BTreeSet<_> = opens.iter().map(|open| (open.file.as_str(), open.function.as_str())).collect();
    let stale: Vec<_> = ALLOWED.iter().filter(|(file, function, _)| !used.contains(&(*file, *function))).collect();
    assert!(
        unexpected.is_empty(),
        "SQLite connections opened outside a store constructor (PERFORMANCE.md section 5, \
         \"Connection architecture\"); open through the store, or add an allowlist entry with its reason: {unexpected:#?}"
    );
    assert!(stale.is_empty(), "allowlist entries that no longer match any open; remove them: {stale:#?}");
}

/// The guard itself: an ad-hoc open fails it, in code or in a macro; test
/// code, comments and strings don't.
#[test]
fn an_ad_hoc_open_is_reported_and_test_code_is_not() {
    let source = r##"
//! Docs may say Connection::open(path).
use rusqlite::Connection;
/* Connection::open_in_memory() in a comment */
pub fn helper(path: &str) -> rusqlite::Result<Connection> {
    let _note = "Connection::open(path)";
    let _raw = r#"Connection::open(path)"#;
    let _c = '{';
    rusqlite::Connection::open(path)
}
impl Store {
    fn open_twice<'a>(&'a self) { let _ = Connection ::
        open_with_flags("x", flags); }
}
fn in_a_macro() { let _ = vec![rusqlite::Connection::open_in_memory()]; }
#[cfg(test)]
mod tests {
    fn fixture() { let _ = Connection::open("x"); }
}
#[cfg(test)]
fn test_only() { let _ = Connection::open_in_memory(); }
#[cfg(all(test, unix))]
fn test_on_unix() { let _ = Connection::open_in_memory(); }
pub fn after() {}
"##;
    let opens = scan("crates/example/src/lib.rs", source).opens;
    let found: Vec<_> = opens.iter().map(|open| open.function.as_str()).collect();
    assert_eq!(found, ["helper", "open_twice", "in_a_macro"]);
    assert!(opens.iter().all(|open| !allowed(open)), "an unlisted file is never allowed");
    let store = scan("crates/noli-core/src/store.rs", "fn open() { Connection::open(p); }\nfn other() { Connection::open(p); }").opens;
    assert_eq!(store.iter().map(allowed).collect::<Vec<_>>(), [true, false], "entries are per function");
}

/// An open belongs to the function whose body contains it, not to the
/// nearest `fn` before it: a nested function or a closure that ends before
/// the open doesn't take it, and an open after an allowed function isn't
/// allowed.
#[test]
fn an_open_is_attributed_to_the_function_that_contains_it() {
    let source = r#"
fn outer() {
    fn helper() {}
    let _f = |x: u8| x;
    let _ = Connection::open("x");
}
impl Store {
    fn open() -> Self { Self }
    const AFTER: () = { let _ = Connection::open("x"); };
}
fn caller() { let _s = "fn open"; let _ = Connection::open("x"); }
fn open() {}
fn
settings() { Connection::open(p); }
"#;
    let opens = scan("crates/noli-core/src/store.rs", source).opens;
    let found: Vec<_> = opens.iter().map(|open| open.function.as_str()).collect();
    assert_eq!(found, ["outer", "", "caller", "settings"]);
    assert!(opens.iter().all(|open| !allowed(open)), "none of these is the allowed `open`: {opens:?}");
}

/// An open inside a function a macro defines belongs to that function, not
/// to the allowed function the macro is written in; one in a `macro_rules!`
/// body outside any function it defines, or in a function named by a macro
/// variable, belongs to none. None of them is allowed (#275 review).
#[test]
fn an_open_in_a_macro_is_never_allowed_by_the_function_around_the_macro() {
    let source = r#"
fn open() {
    macro_rules! define_helper {
        () => {
            fn settings() {
                Connection::open("x");
            }
        }
    }
    define_helper!();
    macro_rules! open_here { () => { Connection::open("x") } }
    macro_rules! named { ($name:ident) => { fn $name() { Connection::open("x"); } } }
    other! { fn generated() { let _ = Connection::open_in_memory(); } }
}
"#;
    let opens = scan("crates/noli-core/src/store.rs", source).opens;
    let found: Vec<_> = opens.iter().map(|open| open.function.as_str()).collect();
    assert_eq!(found, ["settings", "", "", "generated"]);
    assert!(opens.iter().all(|open| !allowed(open)), "the allowed `open` lends its allowance to none of these: {opens:?}");
}

/// A `#[cfg(test)] mod forge;` inside a string doesn't make the real
/// `forge.rs` test-only; a real one makes its module, and everything that
/// module declares or includes, test-only.
#[test]
fn modules_are_test_only_by_their_declarations_not_by_strings() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("crates/demo/src");
    std::fs::create_dir_all(src.join("checks")).unwrap();
    let write = |name: &str, text: &str| std::fs::write(src.join(name), text).unwrap();
    write("lib.rs", "pub const NOTE: &str = r#\"#[cfg(test)] mod forge;\"#;\nmod forge;\n#[cfg(test)]\nmod checks;\n#[cfg(test)]\n#[path = \"elsewhere.rs\"]\nmod renamed;\n");
    write("forge.rs", "pub fn adhoc() { let _ = rusqlite::Connection::open(\"x\"); }\n");
    write("checks.rs", "mod nested;\ninclude!(\"included.rs\");\nfn fixture() { let _ = rusqlite::Connection::open(\"x\"); }\n");
    write("checks/nested.rs", "fn nested() { let _ = rusqlite::Connection::open(\"x\"); }\n");
    write("included.rs", "fn included() { let _ = rusqlite::Connection::open(\"x\"); }\n");
    write("elsewhere.rs", "fn renamed() { let _ = rusqlite::Connection::open(\"x\"); }\n");
    let (scanned, opens) = scan_tree(root.path());
    assert_eq!(scanned, 2, "only lib.rs and forge.rs are production sources");
    assert_eq!(opens, [Open { file: "crates/demo/src/forge.rs".into(), function: "adhoc".into() }]);
}

fn allowed(open: &Open) -> bool {
    ALLOWED.iter().any(|(file, function, _)| *file == open.file && *function == open.function)
}

/// Scans the production sources under `root/crates/*/src`: how many files,
/// and their opens.
fn scan_tree(root: &Path) -> (usize, Vec<Open>) {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root.join("crates")).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            walk(&src, &mut files);
        }
    }
    let scans: Vec<(PathBuf, String, Scan)> = files
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(root.canonicalize().unwrap()).unwrap().components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
            let source = std::fs::read_to_string(&path).unwrap();
            let scan = try_scan(&relative, &source);
            (path, relative, scan)
        })
        .collect();
    let test_only = test_only_files(&scans);
    let production: Vec<_> = scans.into_iter().filter(|(path, ..)| !test_only.contains(path)).collect();
    for (_, relative, scan) in &production {
        if let Some(error) = &scan.error {
            panic!("{relative} does not parse, so its opens cannot be checked: {error}");
        }
    }
    (production.len(), production.into_iter().flat_map(|(.., scan)| scan.opens).collect())
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path.canonicalize().unwrap());
        }
    }
}

/// `*_tests.rs` and `tests.rs`, files of `#[cfg(test)] mod` declarations,
/// and every file a test-only file declares as a module or includes.
fn test_only_files(scans: &[(PathBuf, String, Scan)]) -> BTreeSet<PathBuf> {
    let mut test_only: BTreeSet<PathBuf> = scans.iter()
        .map(|(path, ..)| path)
        .filter(|path| path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            name == "tests.rs" || name.ends_with("_tests.rs")
        }))
        .cloned()
        .collect();
    for (path, _, scan) in scans {
        test_only.extend(scan.modules.iter().filter(|module| module.test).filter_map(|module| module.file(path)));
    }
    loop {
        let children: Vec<PathBuf> = scans
            .iter()
            .filter(|(path, ..)| test_only.contains(path))
            .flat_map(|(path, _, scan)| {
                let dir = path.parent().unwrap();
                let modules = scan.modules.iter().filter_map(|module| module.file(path));
                let includes = scan.includes.iter().filter_map(|include| dir.join(include).canonicalize().ok());
                modules.chain(includes).collect::<Vec<_>>()
            })
            .collect();
        let before = test_only.len();
        test_only.extend(children);
        if test_only.len() == before {
            return test_only;
        }
    }
}

/// A `mod name;` declaration.
#[derive(Debug)]
struct Module {
    name: String,
    path: Option<String>,
    test: bool,
}

impl Module {
    /// The file this declaration in `declaring` loads.
    fn file(&self, declaring: &Path) -> Option<PathBuf> {
        let dir = declaring.parent()?;
        if let Some(path) = &self.path {
            return dir.join(path).canonicalize().ok();
        }
        let stem = declaring.file_stem()?.to_string_lossy();
        let module_dir = if matches!(stem.as_ref(), "lib" | "main" | "mod") { dir.to_path_buf() } else { dir.join(stem.as_ref()) };
        [module_dir.join(format!("{}.rs", self.name)), module_dir.join(&self.name).join("mod.rs")]
            .into_iter()
            .find_map(|candidate| candidate.canonicalize().ok())
    }
}

#[derive(Debug, Default)]
struct Scan {
    opens: Vec<Open>,
    /// Out-of-line module declarations outside `#[cfg(test)]` items, and
    /// `#[cfg(test)]` ones (marked `test`).
    modules: Vec<Module>,
    /// `include!` targets.
    includes: Vec<String>,
    /// Why the file did not parse (an `include!` fragment may not be a file).
    error: Option<String>,
}

fn scan(file: &str, source: &str) -> Scan {
    let scan = try_scan(file, source);
    if let Some(error) = &scan.error {
        panic!("{file} does not parse: {error}");
    }
    scan
}

fn try_scan(file: &str, source: &str) -> Scan {
    let syntax = match syn::parse_file(source) {
        Ok(syntax) => syntax,
        Err(error) => return Scan { error: Some(error.to_string()), ..Scan::default() },
    };
    let mut visitor = Visitor { file, functions: Vec::new(), scan: Scan::default() };
    visitor.visit_file(&syntax);
    visitor.scan
}

struct Visitor<'a> {
    file: &'a str,
    /// The functions enclosing the current node, innermost last.
    functions: Vec<String>,
    scan: Scan,
}

impl Visitor<'_> {
    fn open(&mut self) {
        let function = self.functions.last().cloned().unwrap_or_default();
        self.scan.opens.push(Open { file: self.file.to_owned(), function });
    }

    fn in_function(&mut self, name: &syn::Ident, visit: impl FnOnce(&mut Self)) {
        self.functions.push(name.to_string());
        visit(self);
        self.functions.pop();
    }

    /// `Connection :: open*` among `tokens`, at any depth. A function the
    /// tokens define (`fn name(..) { .. }`) owns the opens in its body; one
    /// whose name is a macro variable (`fn $name`) is never allowed.
    fn opens_in(&mut self, tokens: TokenStream) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        // A function declared here whose body has not started yet.
        let mut declared: Option<String> = None;
        for (at, tree) in trees.iter().enumerate() {
            match tree {
                TokenTree::Group(group) if group.delimiter() == Delimiter::Brace && declared.is_some() => {
                    self.functions.push(declared.take().unwrap_or_default());
                    self.opens_in(group.stream());
                    self.functions.pop();
                }
                TokenTree::Group(group) => self.opens_in(group.stream()),
                TokenTree::Ident(ident) if ident == "fn" => {
                    declared = Some(match trees.get(at + 1) {
                        Some(TokenTree::Ident(name)) => name.to_string(),
                        _ => String::new(),
                    });
                }
                // A declaration without a body.
                TokenTree::Punct(semicolon) if semicolon.as_char() == ';' => declared = None,
                TokenTree::Ident(ident) if ident == "Connection" => {
                    if let [TokenTree::Punct(a), TokenTree::Punct(b), TokenTree::Ident(open), ..] = &trees[at + 1..]
                        && a.as_char() == ':' && b.as_char() == ':' && open.to_string().starts_with("open")
                    {
                        self.open();
                    }
                }
                _ => {}
            }
        }
    }
}

/// Whether `attrs` hold `#[cfg(test)]` or `#[cfg(all(.., test, ..))]`: the
/// item exists only in test builds.
fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let syn::Meta::List(list) = &attr.meta else { return false };
        if !list.path.is_ident("cfg") {
            return false;
        }
        let trees: Vec<TokenTree> = list.tokens.clone().into_iter().collect();
        match trees.as_slice() {
            [TokenTree::Ident(test)] => test == "test",
            [TokenTree::Ident(all), TokenTree::Group(group)] if all == "all" => {
                let mut predicates = vec![Vec::new()];
                for tree in group.stream() {
                    match &tree {
                        TokenTree::Punct(comma) if comma.as_char() == ',' => predicates.push(Vec::new()),
                        _ => predicates.last_mut().unwrap().push(tree),
                    }
                }
                predicates.iter().any(|predicate| matches!(predicate.as_slice(), [TokenTree::Ident(test)] if test == "test"))
            }
            _ => false,
        }
    })
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn path_attr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(pair) if pair.path.is_ident("path") => match &pair.value {
            syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(path), .. }) => Some(path.value()),
            _ => None,
        },
        _ => None,
    })
}

impl<'ast> Visit<'ast> for Visitor<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let test = test_only(item_attrs(item));
        if let syn::Item::Mod(module) = item
            && module.content.is_none()
        {
            self.scan.modules.push(Module { name: module.ident.to_string(), path: path_attr(&module.attrs), test });
        }
        if !test {
            syn::visit::visit_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        let attrs = match item {
            syn::ImplItem::Const(item) => &item.attrs,
            syn::ImplItem::Fn(item) => &item.attrs,
            syn::ImplItem::Type(item) => &item.attrs,
            syn::ImplItem::Macro(item) => &item.attrs,
            _ => return syn::visit::visit_impl_item(self, item),
        };
        if !test_only(attrs) {
            syn::visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        let attrs = match item {
            syn::TraitItem::Const(item) => &item.attrs,
            syn::TraitItem::Fn(item) => &item.attrs,
            syn::TraitItem::Type(item) => &item.attrs,
            syn::TraitItem::Macro(item) => &item.attrs,
            _ => return syn::visit::visit_trait_item(self, item),
        };
        if !test_only(attrs) {
            syn::visit::visit_trait_item(self, item);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if !test_only(&local.attrs) {
            syn::visit::visit_local(self, local);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.in_function(&item.sig.ident, |this| syn::visit::visit_item_fn(this, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.in_function(&item.sig.ident, |this| syn::visit::visit_impl_item_fn(this, item));
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.in_function(&item.sig.ident, |this| syn::visit::visit_trait_item_fn(this, item));
    }

    /// Outside any function, an open has no function name and is never allowed.
    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.functions.push(String::new());
        syn::visit::visit_item_const(self, item);
        self.functions.pop();
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        self.functions.push(String::new());
        syn::visit::visit_impl_item_const(self, item);
        self.functions.pop();
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.functions.push(String::new());
        syn::visit::visit_item_static(self, item);
        self.functions.pop();
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let segments: Vec<_> = path.path.segments.iter().map(|segment| segment.ident.to_string()).collect();
        if let [.., connection, open] = segments.as_slice()
            && connection == "Connection"
            && open.starts_with("open")
        {
            self.open();
        }
        syn::visit::visit_expr_path(self, path);
    }

    /// A `macro_rules!` definition runs where it is invoked, not where it is
    /// written: its opens belong to no function (so are never allowed)
    /// unless the macro defines the function around them.
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item.ident.is_some() {
            self.functions.push(String::new());
            syn::visit::visit_item_macro(self, item);
            self.functions.pop();
        } else {
            syn::visit::visit_item_macro(self, item);
        }
    }

    /// Macro bodies aren't parsed: their tokens are searched instead, and an
    /// `include!` records its file.
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac.path.is_ident("include")
            && let Ok(path) = syn::parse2::<syn::LitStr>(mac.tokens.clone())
        {
            self.scan.includes.push(path.value());
        }
        self.opens_in(mac.tokens.clone());
        syn::visit::visit_macro(self, mac);
    }
}
