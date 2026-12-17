//! Reads a crate's source for IDL generation: every item, with the module it lives in.
//!
//! Follows `mod` declarations to their files and leaves out items the build doesn't compile
//! (`#[cfg(test)]`, and `#[cfg(feature = "...")]` for a feature that is off), so test-only types
//! never reach an IDL.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::{Attribute, Token};

/// An item and the path of the module it is declared in, relative to the crate root
/// (`[]` for `lib.rs`, `["event"]` for `src/event.rs`). A `mod` item comes without its content.
#[derive(Debug, Clone)]
pub struct SourceItem {
    pub module: Vec<String>,
    pub item: syn::Item,
}

/// Every item of the crate in `crate_dir`, rooted at its `[lib] path` or `src/lib.rs`, or an
/// error naming the file that could not be read or parsed. Every feature counts as off.
///
/// # Errors
/// If the library root is missing, or a reachable source file can't be read or parsed.
pub fn crate_items(crate_dir: &Path) -> Result<Vec<SourceItem>, String> {
    let declared = std::fs::read_to_string(crate_dir.join("Cargo.toml"))
        .ok()
        .and_then(|content| content.parse::<toml::Table>().ok())
        .and_then(|manifest| Some(manifest.get("lib")?.get("path")?.as_str()?.to_owned()));
    let relative = declared.unwrap_or_else(|| "src/lib.rs".to_owned());
    let root = crate_dir.join(&relative);
    if !root.exists() {
        return Err(format!("{} has no {relative}", crate_dir.display()));
    }
    crate_items_with(&root, None)
}

/// Every item of the crate whose root file is `root`. With `features`, the crate's enabled
/// features decide its `#[cfg(feature = "...")]` items; without, every feature is off.
///
/// # Errors
/// If a reachable source file can't be read or parsed.
pub(crate) fn crate_items_with(
    root: &Path,
    features: Option<&HashSet<String>>,
) -> Result<Vec<SourceItem>, String> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    collect_file(root, &[], true, features, &mut out, &mut visited)?;
    Ok(out)
}

fn collect_file(
    path: &Path,
    module: &[String],
    is_root: bool,
    features: Option<&HashSet<String>>,
    out: &mut Vec<SourceItem>,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return Ok(());
    }
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let file =
        syn::parse_file(&content).map_err(|e| format!("cannot parse {}: {e}", path.display()))?;

    // rustc looks for submodules beside a crate root, `mod.rs` or `#[path]` file, else in `foo/`.
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let dir = path.parent();
    let sub_base = if is_root || matches!(file_name, "lib.rs" | "mod.rs" | "main.rs") {
        dir.map(Path::to_path_buf)
    } else {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        dir.map(|p| p.join(stem))
    };
    let dirs = Dirs {
        modules: sub_base.as_deref(),
        attr: dir,
    };
    collect_items(&file.items, dirs, module, features, out, visited)
}

/// Where a file's out-of-line modules are looked for: by name, and through `#[path]`.
#[derive(Clone, Copy)]
struct Dirs<'a> {
    modules: Option<&'a Path>,
    attr: Option<&'a Path>,
}

fn collect_items(
    items: &[syn::Item],
    dirs: Dirs<'_>,
    module: &[String],
    features: Option<&HashSet<String>>,
    out: &mut Vec<SourceItem>,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    for item in items {
        if is_cfg_excluded(item_attrs(item), features) {
            continue;
        }
        if let syn::Item::Mod(m) = item {
            out.push(SourceItem {
                module: module.to_vec(),
                item: syn::Item::Mod(syn::ItemMod {
                    attrs: m.attrs.clone(),
                    vis: m.vis.clone(),
                    unsafety: m.unsafety,
                    mod_token: m.mod_token,
                    ident: m.ident.clone(),
                    content: None,
                    semi: m.semi,
                }),
            });
            let mut inner_module = module.to_vec();
            inner_module.push(m.ident.to_string());
            if let Some((_, inner)) = &m.content {
                let inner_base = match path_attr(m) {
                    Some(path) => dirs.attr.map(|d| d.join(path)),
                    None => dirs.modules.map(|d| d.join(m.ident.to_string())),
                };
                let inner_dirs = Dirs {
                    modules: inner_base.as_deref(),
                    attr: inner_base.as_deref(),
                };
                collect_items(inner, inner_dirs, &inner_module, features, out, visited)?;
            } else if let Some((path, from_attr)) = mod_file_path(m, dirs) {
                collect_file(&path, &inner_module, from_attr, features, out, visited)?;
            }
            continue;
        }
        out.push(SourceItem {
            module: module.to_vec(),
            item: item.clone(),
        });
    }
    Ok(())
}

fn item_attrs(item: &syn::Item) -> &[Attribute] {
    match item {
        syn::Item::Struct(s) => &s.attrs,
        syn::Item::Enum(e) => &e.attrs,
        syn::Item::Fn(f) => &f.attrs,
        syn::Item::Trait(t) => &t.attrs,
        syn::Item::Impl(i) => &i.attrs,
        syn::Item::Type(t) => &t.attrs,
        syn::Item::Static(s) => &s.attrs,
        syn::Item::Const(c) => &c.attrs,
        syn::Item::Mod(m) => &m.attrs,
        syn::Item::Use(u) => &u.attrs,
        syn::Item::ExternCrate(e) => &e.attrs,
        syn::Item::Union(u) => &u.attrs,
        syn::Item::Macro(m) => &m.attrs,
        syn::Item::TraitAlias(t) => &t.attrs,
        syn::Item::ForeignMod(f) => &f.attrs,
        _ => &[],
    }
}

/// The file of an out-of-line `mod`, and whether a `#[path]` attribute named it.
fn mod_file_path(m: &syn::ItemMod, dirs: Dirs<'_>) -> Option<(PathBuf, bool)> {
    if let Some(p) = path_attr(m).and_then(|path| Some(dirs.attr?.join(path))) {
        if p.exists() {
            return Some((p, true));
        }
    }

    let base_dir = dirs.modules?;
    let mod_name = m.ident.to_string();
    let flat = base_dir.join(format!("{mod_name}.rs"));
    if flat.exists() {
        return Some((flat, false));
    }
    let nested = base_dir.join(&mod_name).join("mod.rs");
    if nested.exists() {
        return Some((nested, false));
    }
    None
}

/// The value of the `mod`'s `#[path = "..."]` attribute.
fn path_attr(m: &syn::ItemMod) -> Option<String> {
    m.attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(syn::MetaNameValue {
            path,
            value:
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(s),
                    ..
                }),
            ..
        }) if path.is_ident("path") => Some(s.value()),
        _ => None,
    })
}

/// Whether a `#[cfg]` leaves the item out. With the enabled `features` known, only a predicate
/// that is surely false does. `#[cfg_attr]` never does: it only adds attributes.
fn is_cfg_excluded(attrs: &[Attribute], features: Option<&HashSet<String>>) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("cfg"))
        .any(|attr| match features {
            Some(features) => attr
                .parse_args::<syn::Meta>()
                .is_ok_and(|predicate| cfg_value(&predicate, features) == Some(false)),
            None => cfg_meta_excludes(&attr.meta),
        })
}

/// A cfg predicate's value in a non-test build with `features` on, `None` where the target
/// decides.
fn cfg_value(predicate: &syn::Meta, features: &HashSet<String>) -> Option<bool> {
    match predicate {
        syn::Meta::Path(path) => ["test", "doc", "doctest"]
            .iter()
            .any(|name| path.is_ident(name))
            .then_some(false),
        syn::Meta::NameValue(nv) if nv.path.is_ident("feature") => match &nv.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => Some(features.contains(&s.value())),
            _ => None,
        },
        syn::Meta::NameValue(_) => None,
        syn::Meta::List(list) => {
            let args = list
                .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
                .ok()?;
            let values: Vec<Option<bool>> =
                args.iter().map(|arg| cfg_value(arg, features)).collect();
            let all = |value: bool| values.iter().all(|v| *v == Some(value));
            if list.path.is_ident("all") {
                if values.contains(&Some(false)) {
                    Some(false)
                } else {
                    all(true).then_some(true)
                }
            } else if list.path.is_ident("any") {
                if values.contains(&Some(true)) {
                    Some(true)
                } else {
                    all(false).then_some(false)
                }
            } else if list.path.is_ident("not") {
                match values.as_slice() {
                    [value] => value.map(|v| !v),
                    _ => None,
                }
            } else {
                None
            }
        },
    }
}

/// The rule with every feature off: `test` or `feature` outside `not(...)` excludes, and an
/// `any(...)` only when all its alternatives do. `target_feature` doesn't match.
fn cfg_meta_excludes(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test") || path.is_ident("feature"),
        syn::Meta::NameValue(nv) => nv.path.is_ident("feature"),
        syn::Meta::List(list) if list.path.is_ident("cfg") => {
            cfg_tokens_have_exclusion(&list.tokens, false)
        },
        _ => false,
    }
}

/// Whether `tokens` exclude under that rule. Within `any(...)` (`in_any`) every alternative
/// must, so `any(not(test), feature = "x")` stays in.
fn cfg_tokens_have_exclusion(tokens: &proc_macro2::TokenStream, in_any: bool) -> bool {
    let mut iter = tokens.clone().into_iter().peekable();
    let mut alternatives: Vec<bool> = Vec::new();

    while let Some(token) = iter.next() {
        match token {
            proc_macro2::TokenTree::Ident(ident) if ident == "not" => {
                // `not(test)` marks production-only items, which stay.
                if let Some(proc_macro2::TokenTree::Group(_)) = iter.peek() {
                    iter.next();
                }
            },
            proc_macro2::TokenTree::Ident(ident) if ident == "any" => {
                let next = iter.peek().cloned();
                if let Some(proc_macro2::TokenTree::Group(group)) = next {
                    iter.next();
                    let mut all_exclude = true;
                    let mut alt_count = 0;
                    for alt_token in group.stream().clone() {
                        match alt_token {
                            proc_macro2::TokenTree::Group(alt_group) => {
                                alt_count += 1;
                                if !cfg_tokens_have_exclusion(&alt_group.stream(), true) {
                                    all_exclude = false;
                                }
                            },
                            proc_macro2::TokenTree::Ident(alt_ident) => {
                                alt_count += 1;
                                if alt_ident != "test" && alt_ident != "feature" {
                                    all_exclude = false;
                                }
                            },
                            _ => {},
                        }
                    }
                    // An `any` that can't be read is taken to exclude.
                    if alt_count == 0 {
                        return true;
                    }
                    if in_any {
                        alternatives.push(all_exclude);
                    } else if all_exclude {
                        return true;
                    }
                }
            },
            proc_macro2::TokenTree::Ident(ident) => {
                if ident == "test" || ident == "feature" {
                    if in_any {
                        alternatives.push(true);
                    } else {
                        return true;
                    }
                }
            },
            proc_macro2::TokenTree::Group(group) => {
                let result = cfg_tokens_have_exclusion(&group.stream(), in_any);
                if in_any {
                    alternatives.push(result);
                } else if result {
                    return true;
                }
            },
            _ => {},
        }
    }

    in_any && !alternatives.is_empty() && alternatives.iter().all(|&b| b)
}
