//! The production source walk: every source file a non-test build of a
//! shipped crate compiles, derived the way the compiler derives it, not from
//! file names.
//!
//! The walk starts at each crate's roots (`src/lib.rs`, `src/main.rs`,
//! `src/bin/*.rs`, `src/bin/*/main.rs`) and follows every `mod` declaration a non-test build
//! keeps, so a file reached only through a `#[cfg(test)]` declaration, and a
//! file no declaration reaches, never count. A `cfg` predicate is read with
//! `test` false and every other atom unknown, so `cfg(any(test, feature =
//! "x"))` stays production. [`is_test_only`] is the same reading for a
//! caller pruning the items, statements, arms, fields and expressions inside
//! a kept file, where inline test modules live; the `*_attrs` accessors hand
//! it the attributes of each node kind.
//!
//! Every shape the walk cannot classify (an unreadable or unparseable
//! source, a `cfg_attr` that could add a `path` or `cfg`, a `mod`
//! declaration inside an inline module, a manifest that turns off target
//! discovery or points a lib or bin target at a file the walk does not root
//! at) is an error, never a skip: fewer
//! files on the production side would let a check built on the walk pass by
//! checking less.

use std::path::{Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, ImplItem, Item, Meta, Token, TraitItem};

/// Crates linked only as dev-dependencies; nothing in them ships.
const DEV_ONLY_CRATES: &[&str] = &["routectl-testkit", "routectl-wiremock"];

/// The workspace `crates/` directory.
pub fn workspace_crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("the crates directory resolves from this crate's manifest")
}

/// One production source: its path relative to `crates/`, its directory,
/// and its parse.
pub struct ProductionFile {
    pub relative: String,
    pub dir: PathBuf,
    pub parsed: syn::File,
}

/// Every source file a non-test build compiles, across every shipped crate
/// under `crates_dir`, sorted by path.
pub fn production_files(crates_dir: &Path) -> Result<Vec<ProductionFile>, String> {
    let mut crates = read_dir_sorted(crates_dir)?;
    crates.retain(|dir| dir.is_dir() && dir.join("Cargo.toml").is_file());
    let mut files = Vec::new();
    for crate_dir in crates {
        let name = file_name(&crate_dir);
        if DEV_ONLY_CRATES.contains(&name.as_str()) {
            continue;
        }
        for root in crate_roots(&crate_dir)? {
            let child_dir = root
                .parent()
                .expect("a crate root has a parent")
                .to_path_buf();
            walk_module(crates_dir, &root, &child_dir, &mut files)?;
        }
    }
    files.sort_by(|a, b| a.relative.cmp(&b.relative));
    Ok(files)
}

/// A crate's compilation roots: `src/lib.rs`, `src/main.rs`, every
/// `src/bin/*.rs` and every `src/bin/*/main.rs`, after checking that its
/// manifest declares no lib or bin target outside them.
fn crate_roots(crate_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let src = crate_dir.join("src");
    let mut roots: Vec<PathBuf> = ["lib.rs", "main.rs"]
        .iter()
        .map(|name| src.join(name))
        .filter(|path| path.is_file())
        .collect();
    let bin = src.join("bin");
    if bin.is_dir() {
        for path in read_dir_sorted(&bin)? {
            if path.is_dir() {
                roots.extend(Some(path.join("main.rs")).filter(|main| main.is_file()));
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                roots.push(path);
            }
        }
    }
    let relative: Vec<String> = roots
        .iter()
        .filter_map(|root| root.strip_prefix(crate_dir).ok())
        .map(|root| root.to_string_lossy().replace('\\', "/"))
        .collect();
    refuse_unmodelled_targets(crate_dir, &relative)?;
    Ok(roots)
}

/// Target-discovery switches that change which files a build compiles.
const DISCOVERY_SWITCHES: &[&str] = &["autolib", "autobins"];

/// A manifest that turns target discovery off, or gives a `[lib]` or
/// `[[bin]]` a `path` the walk does not root at, builds files this walk
/// would not see, so it is refused. `[[test]]`, `[[bench]]` and
/// `[[example]]` targets never ship and are not read.
fn refuse_unmodelled_targets(crate_dir: &Path, roots: &[String]) -> Result<(), String> {
    let manifest_path = crate_dir.join("Cargo.toml");
    let shown = manifest_path.display();
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|err| format!("cannot read {shown}: {err}"))?;
    let manifest: toml::Table =
        toml::from_str(&text).map_err(|err| format!("cannot parse {shown}: {err}"))?;
    let package = manifest.get("package").and_then(toml::Value::as_table);
    for switch in DISCOVERY_SWITCHES {
        if let Some(value) = package.and_then(|package| package.get(*switch)) {
            return Err(format!(
                "{shown} sets `{switch} = {value}`; this walk only models default target \
                 discovery"
            ));
        }
    }
    let lib = manifest
        .get("lib")
        .map(std::slice::from_ref)
        .unwrap_or_default();
    let bins = match manifest.get("bin") {
        None => &[][..],
        Some(toml::Value::Array(bins)) => bins.as_slice(),
        Some(_) => return Err(format!("{shown} has a `bin` key that is not `[[bin]]`")),
    };
    for (kind, target) in lib
        .iter()
        .map(|target| ("lib", target))
        .chain(bins.iter().map(|target| ("bin", target)))
    {
        let Some(path) = target.get("path") else {
            continue;
        };
        let Some(path) = path.as_str() else {
            return Err(format!(
                "{shown} gives a {kind} target a `path` that is not a string"
            ));
        };
        if !roots.iter().any(|root| root == path) {
            return Err(format!(
                "{shown} points a {kind} target at {path:?}, which this walk does not root at; \
                 move the target to a default location"
            ));
        }
    }
    Ok(())
}

/// Parse `file`, keep it, and recurse into every `mod` declaration it keeps
/// in a non-test build. `child_dir` is where its undecorated declarations
/// resolve.
fn walk_module(
    crates_dir: &Path,
    file: &Path,
    child_dir: &Path,
    out: &mut Vec<ProductionFile>,
) -> Result<(), String> {
    let relative = file
        .strip_prefix(crates_dir)
        .map_err(|_| format!("{} lies outside the crates directory", file.display()))?
        .to_string_lossy()
        .into_owned();
    let source =
        std::fs::read_to_string(file).map_err(|err| format!("cannot read {relative}: {err}"))?;
    let parsed =
        syn::parse_file(&source).map_err(|err| format!("cannot parse {relative}: {err}"))?;
    let declared = declared_modules(&relative, &parsed.items)?;
    let own_dir = file.parent().expect("a source file has a parent");
    out.push(ProductionFile {
        relative,
        dir: own_dir.to_path_buf(),
        parsed,
    });
    for declaration in declared {
        let (path, nested_dir) = match declaration.path {
            // A file loaded through `#[path]` owns its directory, as `mod.rs`
            // does.
            Some(path) => {
                let path = own_dir.join(path);
                let dir = path
                    .parent()
                    .expect("a module path has a parent")
                    .to_path_buf();
                (path, dir)
            }
            None => resolve_module(child_dir, &declaration.name)?,
        };
        walk_module(crates_dir, &path, &nested_dir, out)?;
    }
    Ok(())
}

/// Where an undecorated `mod name;` in a file whose children live in
/// `child_dir` resolves, and where that module's own children live.
fn resolve_module(child_dir: &Path, name: &str) -> Result<(PathBuf, PathBuf), String> {
    let flat = child_dir.join(format!("{name}.rs"));
    let nested = child_dir.join(name).join("mod.rs");
    match (flat.is_file(), nested.is_file()) {
        (true, false) => Ok((flat, child_dir.join(name))),
        (false, true) => Ok((nested, child_dir.join(name))),
        (true, true) => Err(format!(
            "mod {name} is ambiguous: both {} and {} exist",
            flat.display(),
            nested.display()
        )),
        (false, false) => Err(format!(
            "mod {name} resolves to no file under {}",
            child_dir.display()
        )),
    }
}

/// A `mod name;` declaration a non-test build keeps.
struct ModDeclaration {
    name: String,
    path: Option<String>,
}

/// The out-of-line module declarations at the top level of a file that a
/// non-test build keeps.
fn declared_modules(file: &str, items: &[Item]) -> Result<Vec<ModDeclaration>, String> {
    let mut declared = Vec::new();
    for item in items {
        let Item::Mod(module) = item else {
            continue;
        };
        if is_test_only(file, &module.attrs)? {
            continue;
        }
        match &module.content {
            None => declared.push(ModDeclaration {
                name: module.ident.to_string(),
                path: path_attribute(file, &module.attrs)?,
            }),
            Some((_, inner)) => refuse_nested_declarations(file, inner)?,
        }
    }
    Ok(declared)
}

/// An inline module that declares an out-of-line one resolves it relative to
/// a directory this walk does not model, so it is refused.
fn refuse_nested_declarations(file: &str, items: &[Item]) -> Result<(), String> {
    for item in items {
        let Item::Mod(module) = item else {
            continue;
        };
        if is_test_only(file, &module.attrs)? {
            continue;
        }
        match &module.content {
            None => {
                return Err(format!(
                    "{file} declares `mod {};` inside an inline module; this walk does not \
                     resolve that path",
                    module.ident
                ));
            }
            Some((_, inner)) => refuse_nested_declarations(file, inner)?,
        }
    }
    Ok(())
}

fn path_attribute(file: &str, attrs: &[Attribute]) -> Result<Option<String>, String> {
    for attr in attrs {
        if !attr.path().is_ident("path") {
            continue;
        }
        let Meta::NameValue(pair) = &attr.meta else {
            return Err(format!(
                "{file} carries a `path` attribute that is not `path = \"..\"`"
            ));
        };
        let Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(path),
            ..
        }) = &pair.value
        else {
            return Err(format!(
                "{file} carries a `path` attribute whose value is not a string"
            ));
        };
        return Ok(Some(path.value()));
    }
    Ok(None)
}

pub const fn item_attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => i.attrs.as_slice(),
        Item::Enum(i) => i.attrs.as_slice(),
        Item::ExternCrate(i) => i.attrs.as_slice(),
        Item::Fn(i) => i.attrs.as_slice(),
        Item::ForeignMod(i) => i.attrs.as_slice(),
        Item::Impl(i) => i.attrs.as_slice(),
        Item::Macro(i) => i.attrs.as_slice(),
        Item::Mod(i) => i.attrs.as_slice(),
        Item::Static(i) => i.attrs.as_slice(),
        Item::Struct(i) => i.attrs.as_slice(),
        Item::Trait(i) => i.attrs.as_slice(),
        Item::TraitAlias(i) => i.attrs.as_slice(),
        Item::Type(i) => i.attrs.as_slice(),
        Item::Union(i) => i.attrs.as_slice(),
        Item::Use(i) => i.attrs.as_slice(),
        _ => &[],
    }
}

pub const fn impl_item_attrs(item: &ImplItem) -> &[Attribute] {
    match item {
        ImplItem::Const(i) => i.attrs.as_slice(),
        ImplItem::Fn(i) => i.attrs.as_slice(),
        ImplItem::Type(i) => i.attrs.as_slice(),
        ImplItem::Macro(i) => i.attrs.as_slice(),
        _ => &[],
    }
}

pub const fn trait_item_attrs(item: &TraitItem) -> &[Attribute] {
    match item {
        TraitItem::Const(i) => i.attrs.as_slice(),
        TraitItem::Fn(i) => i.attrs.as_slice(),
        TraitItem::Type(i) => i.attrs.as_slice(),
        TraitItem::Macro(i) => i.attrs.as_slice(),
        _ => &[],
    }
}

pub const fn expr_attrs(expr: &Expr) -> &[Attribute] {
    match expr {
        Expr::Array(e) => e.attrs.as_slice(),
        Expr::Assign(e) => e.attrs.as_slice(),
        Expr::Async(e) => e.attrs.as_slice(),
        Expr::Await(e) => e.attrs.as_slice(),
        Expr::Binary(e) => e.attrs.as_slice(),
        Expr::Block(e) => e.attrs.as_slice(),
        Expr::Break(e) => e.attrs.as_slice(),
        Expr::Call(e) => e.attrs.as_slice(),
        Expr::Cast(e) => e.attrs.as_slice(),
        Expr::Closure(e) => e.attrs.as_slice(),
        Expr::Const(e) => e.attrs.as_slice(),
        Expr::Continue(e) => e.attrs.as_slice(),
        Expr::Field(e) => e.attrs.as_slice(),
        Expr::ForLoop(e) => e.attrs.as_slice(),
        Expr::Group(e) => e.attrs.as_slice(),
        Expr::If(e) => e.attrs.as_slice(),
        Expr::Index(e) => e.attrs.as_slice(),
        Expr::Infer(e) => e.attrs.as_slice(),
        Expr::Let(e) => e.attrs.as_slice(),
        Expr::Lit(e) => e.attrs.as_slice(),
        Expr::Loop(e) => e.attrs.as_slice(),
        Expr::Macro(e) => e.attrs.as_slice(),
        Expr::Match(e) => e.attrs.as_slice(),
        Expr::MethodCall(e) => e.attrs.as_slice(),
        Expr::Paren(e) => e.attrs.as_slice(),
        Expr::Path(e) => e.attrs.as_slice(),
        Expr::Range(e) => e.attrs.as_slice(),
        Expr::RawAddr(e) => e.attrs.as_slice(),
        Expr::Reference(e) => e.attrs.as_slice(),
        Expr::Repeat(e) => e.attrs.as_slice(),
        Expr::Return(e) => e.attrs.as_slice(),
        Expr::Struct(e) => e.attrs.as_slice(),
        Expr::Try(e) => e.attrs.as_slice(),
        Expr::TryBlock(e) => e.attrs.as_slice(),
        Expr::Tuple(e) => e.attrs.as_slice(),
        Expr::Unary(e) => e.attrs.as_slice(),
        Expr::Unsafe(e) => e.attrs.as_slice(),
        Expr::While(e) => e.attrs.as_slice(),
        Expr::Yield(e) => e.attrs.as_slice(),
        _ => &[],
    }
}

/// Three-valued truth of a `cfg` predicate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Truth {
    False,
    Unknown,
    True,
}

/// Whether no non-test configuration compiles a node carrying `attrs`.
/// Several `cfg` attributes are a conjunction, so one that cannot hold
/// without `test` is enough.
pub fn is_test_only(file: &str, attrs: &[Attribute]) -> Result<bool, String> {
    let mut test_only = false;
    for attr in attrs {
        if attr.path().is_ident("cfg_attr") {
            refuse_gating_cfg_attr(file, attr)?;
            continue;
        }
        if !attr.path().is_ident("cfg") {
            continue;
        }
        let predicate = attr
            .parse_args::<Meta>()
            .map_err(|err| format!("{file} carries a `cfg` this walk cannot parse ({err})"))?;
        if evaluate_without_test(file, &predicate)? == Truth::False {
            test_only = true;
        }
    }
    Ok(test_only)
}

/// A `cfg_attr` that can add a `path` or a `cfg` changes the module tree or
/// the gating under a configuration this walk does not evaluate.
fn refuse_gating_cfg_attr(file: &str, attr: &Attribute) -> Result<(), String> {
    let nested = attr
        .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .map_err(|err| format!("{file} carries a `cfg_attr` this walk cannot parse ({err})"))?;
    for injected in nested.iter().skip(1) {
        let path = injected.path();
        if path.is_ident("path") || path.is_ident("cfg") || path.is_ident("cfg_attr") {
            return Err(format!(
                "{file} carries a `cfg_attr` that can add a `path` or `cfg`; this walk cannot \
                 classify it"
            ));
        }
    }
    Ok(())
}

/// Evaluate a `cfg` predicate with `test` false and every other atom
/// unknown.
fn evaluate_without_test(file: &str, meta: &Meta) -> Result<Truth, String> {
    match meta {
        Meta::Path(path) => Ok(if path.is_ident("test") {
            Truth::False
        } else {
            Truth::Unknown
        }),
        Meta::NameValue(_) => Ok(Truth::Unknown),
        Meta::List(list) => {
            let operands: Vec<Meta> = list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .map_err(|err| format!("{file} carries a `cfg` this walk cannot parse ({err})"))?
                .into_iter()
                .collect();
            let truths = operands
                .iter()
                .map(|operand| evaluate_without_test(file, operand))
                .collect::<Result<Vec<Truth>, String>>()?;
            if list.path.is_ident("not") {
                let [only] = truths[..] else {
                    return Err(format!(
                        "{file} carries a `cfg(not(..))` without one operand"
                    ));
                };
                return Ok(match only {
                    Truth::False => Truth::True,
                    Truth::Unknown => Truth::Unknown,
                    Truth::True => Truth::False,
                });
            }
            if list.path.is_ident("all") {
                return Ok(if truths.contains(&Truth::False) {
                    Truth::False
                } else if truths.contains(&Truth::Unknown) {
                    Truth::Unknown
                } else {
                    Truth::True
                });
            }
            if list.path.is_ident("any") {
                return Ok(if truths.contains(&Truth::True) {
                    Truth::True
                } else if truths.contains(&Truth::Unknown) {
                    Truth::Unknown
                } else {
                    Truth::False
                });
            }
            Ok(Truth::Unknown)
        }
    }
}

fn read_dir_sorted(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
    let mut paths = entries
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<Vec<PathBuf>>>()
        .map_err(|err| format!("cannot read an entry of {}: {err}", dir.display()))?;
    paths.sort();
    Ok(paths)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}
