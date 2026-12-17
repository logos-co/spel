//! Finds the definition a type path names, the way the compiler does: through the module's own
//! items, its submodules, its `use` and `extern crate` declarations and their `pub use` chains,
//! its glob imports, and then the crates it depends on. Crates are read only when a path reaches
//! them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use syn::{Item, UseTree, Visibility};

use crate::dep_walk::{crate_graph, CrateGraph};
use crate::source::{crate_items_with, SourceItem};

/// A module of a crate: the crate's canonical directory and the module's path from its root.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scope {
    pub krate: PathBuf,
    pub module: Vec<String>,
}

/// A struct, enum or type alias, and the module it is defined in.
#[derive(Debug, Clone)]
pub struct Definition {
    pub item: Item,
    pub scope: Scope,
}

impl Definition {
    /// The item's name.
    #[must_use]
    pub fn name(&self) -> String {
        type_name(&self.item).unwrap_or_default()
    }

    /// Where the item is defined, for telling two items of one name apart.
    #[must_use]
    pub fn location(&self) -> String {
        let mut path = self.scope.module.clone();
        path.push(self.name());
        format!("`{}` in {}", path.join("::"), self.scope.krate.display())
    }
}

enum Target {
    Type(Box<Definition>),
    Module(Scope),
}

/// Marks a path written with a leading `::`, whose next segment is a crate.
const EXTERN: &str = "::";

/// Steps one path may take, so a tangle of glob re-exports fails instead of hanging.
const STEPS: usize = 100_000;

/// A name a module binds with `use` or `extern crate`, or a glob (`name: None`).
struct Binding {
    name: Option<String>,
    path: Vec<String>,
    vis: Visibility,
}

/// States already tried: the module, the path, and the module a glob was written in.
type Seen = HashSet<(Scope, Vec<String>, Option<Scope>)>;

/// The crates a program's types can come from, read on first use.
pub struct Imports {
    manifest: PathBuf,
    graph: Option<Option<CrateGraph>>,
    sources: HashMap<PathBuf, Rc<Vec<SourceItem>>>,
    /// The module each glob of a module leads to, in the module's glob order.
    globs: HashMap<Scope, Rc<Vec<Option<Scope>>>>,
    /// The imports whose own paths are being resolved.
    following: Vec<(Scope, String)>,
    /// Set when a lookup met an import still being followed: the name is pending, not absent.
    pending: bool,
    steps: usize,
    warnings: Vec<String>,
}

impl Imports {
    /// Imports for the package whose manifest is `manifest`.
    #[must_use]
    pub fn new(manifest: PathBuf) -> Self {
        Self {
            manifest,
            graph: None,
            sources: HashMap::new(),
            globs: HashMap::new(),
            following: Vec::new(),
            pending: false,
            steps: 0,
            warnings: Vec::new(),
        }
    }

    /// Items already read for the crate in `dir` (canonical), so they aren't read again.
    pub fn add_source(&mut self, dir: PathBuf, items: Rc<Vec<SourceItem>>) {
        self.sources.insert(dir, items);
    }

    /// What went wrong reading the graph or a crate since the last call.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// The struct, enum or alias `path` names when written in `scope`.
    pub fn resolve(&mut self, path: &syn::Path, scope: &Scope) -> Option<Definition> {
        let mut segments: Vec<String> = Vec::new();
        if path.leading_colon.is_some() {
            // In 2015 a leading `::` is the crate root.
            let root = if self.is_2015(&scope.krate) {
                "crate"
            } else {
                EXTERN
            };
            segments.push(root.to_owned());
        }
        segments.extend(path.segments.iter().map(|s| s.ident.to_string()));
        self.steps = 0;
        let target = self.resolve_in(scope, &segments, None, &mut Seen::new());
        if self.steps > STEPS {
            let written: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            let colon = if path.leading_colon.is_some() {
                "::"
            } else {
                ""
            };
            self.warnings.push(format!(
                "gave up following the imports of `{colon}{}` after {STEPS} steps, so the type \
                 counts as undefined",
                written.join("::")
            ));
            return None;
        }
        match target {
            Some(Target::Type(definition)) => Some(*definition),
            _ => None,
        }
    }

    /// `importer` is the module a glob was written in when `scope` is reached through the glob:
    /// it sees only the names visible to it.
    fn resolve_in(
        &mut self,
        scope: &Scope,
        segments: &[String],
        importer: Option<&Scope>,
        seen: &mut Seen,
    ) -> Option<Target> {
        self.steps += 1;
        if self.steps > STEPS {
            return None;
        }
        // Glob imports may cycle (`pub use super::*` both ways).
        if !seen.insert((scope.clone(), segments.to_vec(), importer.cloned())) {
            return None;
        }
        let Some((first, rest)) = segments.split_first() else {
            return Some(Target::Module(scope.clone()));
        };
        let at = |module: Vec<String>| Scope {
            krate: scope.krate.clone(),
            module,
        };
        match first.as_str() {
            "crate" => return self.resolve_in(&at(Vec::new()), rest, None, seen),
            "self" => return self.resolve_in(scope, rest, None, seen),
            "super" => {
                let mut parent = scope.module.clone();
                parent.pop()?;
                return self.resolve_in(&at(parent), rest, None, seen);
            },
            EXTERN => {
                let (name, rest) = rest.split_first()?;
                let items = self.items(&scope.krate)?;
                let krate = self.extern_crate(&scope.krate, &items, name)?;
                return self.resolve_in(&krate, rest, None, seen);
            },
            _ => {},
        }
        let sees = |vis: Option<&Visibility>| importer.is_none_or(|from| visible(vis, scope, from));

        let items = self.items(&scope.krate)?;
        let here = || items.iter().filter(|source| source.module == scope.module);
        if rest.is_empty() {
            if let Some(source) = here().find(|s| type_name(&s.item).as_ref() == Some(first)) {
                if !sees(item_vis(&source.item)) {
                    return None;
                }
                return Some(Target::Type(Box::new(Definition {
                    item: source.item.clone(),
                    scope: scope.clone(),
                })));
            }
        }
        if let Some(source) = here().find(|s| matches!(&s.item, Item::Mod(m) if m.ident == first)) {
            if !sees(item_vis(&source.item)) {
                return None;
            }
            let mut submodule = scope.module.clone();
            submodule.push(first.clone());
            return self.resolve_in(&at(submodule), rest, None, seen);
        }

        let bindings = self.bindings(&items, scope);
        let mut hidden = Vec::new();
        for binding in &bindings {
            if binding.name.as_ref() != Some(first) {
                continue;
            }
            // An import still being followed shadows the module's globs, as in rustc.
            if importer.is_some() && self.following.contains(&(scope.clone(), first.clone())) {
                self.pending = true;
                return None;
            }
            if !sees(Some(&binding.vis)) {
                // Followed only if a glob supplies the name: following every one is factorial.
                hidden.push(binding);
                continue;
            }
            let outer = std::mem::take(&mut self.pending);
            let target = match self.follow(scope, first, &binding.path) {
                Some(target) if rest.is_empty() => Some(target),
                Some(Target::Module(module)) => self.resolve_in(&module, rest, None, seen),
                _ => None,
            };
            let pending = self.pending;
            self.pending |= outer;
            // A pending import shadows the module's globs too.
            if target.is_some() || pending {
                return target;
            }
        }
        let from = importer.map_or_else(|| scope.clone(), |importer| narrowest(importer, scope));
        let globs: Vec<&Binding> = bindings.iter().filter(|b| b.name.is_none()).collect();
        let targets = self.glob_targets(scope, &globs);
        for (binding, module) in globs.iter().zip(targets.iter()) {
            let Some(module) = module.as_ref().filter(|_| sees(Some(&binding.vis))) else {
                continue;
            };
            if hidden.is_empty() {
                if let Some(target) = self.resolve_in(module, segments, Some(&from), seen) {
                    return Some(target);
                }
                continue;
            }
            // A copy, so states this search marks stay open to other routes if it is shadowed.
            let mut trial = seen.clone();
            let target = self.resolve_in(module, segments, Some(&from), &mut trial);
            if target.is_none() {
                // Nothing found, so the marks hold for every route.
                *seen = trial;
                continue;
            }
            // A named import shadows the module's globs even where the importer can't see it.
            let outer = std::mem::take(&mut self.pending);
            let shadowed = hidden
                .iter()
                .any(|b| self.follow(scope, first, &b.path).is_some());
            let pending = self.pending;
            self.pending |= outer;
            if shadowed || pending {
                return None;
            }
            return target;
        }

        // The extern prelude: a glob never imports it.
        if importer.is_some() {
            return None;
        }
        let krate = self.extern_crate(&scope.krate, &items, first)?;
        self.resolve_in(&krate, rest, None, seen)
    }

    /// What the import of `name` in `scope` names. An import's own path never resolves through
    /// the import (`use log::{log, Level}`).
    fn follow(&mut self, scope: &Scope, name: &str, path: &[String]) -> Option<Target> {
        let key = (scope.clone(), name.to_owned());
        if self.following.contains(&key) {
            return None;
        }
        self.following.push(key);
        let target = self.resolve_in(scope, path, None, &mut Seen::new());
        self.following.pop();
        target
    }

    /// The modules the globs of `scope` lead to, each resolved once. A glob path may start with a
    /// name another glob brings in, so paths are retried until a pass resolves nothing new. A
    /// call back into the same module reads the list so far.
    fn glob_targets(&mut self, scope: &Scope, globs: &[&Binding]) -> Rc<Vec<Option<Scope>>> {
        if let Some(targets) = self.globs.get(scope) {
            return Rc::clone(targets);
        }
        // Whichever import is being followed doesn't change what a glob leads to.
        let following = std::mem::take(&mut self.following);
        let pending = self.pending;
        let mut targets: Vec<Option<Scope>> = vec![None; globs.len()];
        self.globs.insert(scope.clone(), Rc::new(targets.clone()));
        loop {
            let mut progress = false;
            for (target, glob) in targets.iter_mut().zip(globs) {
                if target.is_some() {
                    continue;
                }
                let resolved = self.resolve_in(scope, &glob.path, None, &mut Seen::new());
                if let Some(Target::Module(module)) = resolved {
                    *target = Some(module);
                    progress = true;
                }
            }
            self.globs.insert(scope.clone(), Rc::new(targets.clone()));
            if !progress {
                break;
            }
        }
        self.following = following;
        self.pending = pending;
        Rc::new(targets)
    }

    /// The crate `name` stands for in the extern prelude of the crate in `dir`: a dependency, or
    /// an `extern crate` at the crate root.
    fn extern_crate(&mut self, dir: &Path, items: &[SourceItem], name: &str) -> Option<Scope> {
        if let Some(dependency) = self.dependency(dir, name) {
            return Some(root(dependency));
        }
        let renamed = items.iter().find_map(|source| match &source.item {
            Item::ExternCrate(e) if source.module.is_empty() => {
                let bound = e.rename.as_ref().map_or(&e.ident, |(_, rename)| rename);
                (bound == name).then(|| e.ident.to_string())
            },
            _ => None,
        })?;
        if renamed == "self" {
            return Some(root(dir.to_path_buf()));
        }
        self.dependency(dir, &renamed).map(root)
    }

    fn dependency(&mut self, dir: &Path, name: &str) -> Option<PathBuf> {
        self.graph()?.dependency(dir, name).map(Path::to_path_buf)
    }

    fn is_2015(&mut self, dir: &Path) -> bool {
        self.graph().and_then(|graph| graph.edition(dir)) == Some("2015")
    }

    fn bindings(&mut self, items: &[SourceItem], scope: &Scope) -> Vec<Binding> {
        let crate_relative = self.is_2015(&scope.krate);
        let mut out = Vec::new();
        for source in items.iter().filter(|s| s.module == scope.module) {
            match &source.item {
                Item::Use(item) => {
                    let mut prefix = Vec::new();
                    if item.leading_colon.is_some() {
                        prefix.push(EXTERN.to_owned());
                    }
                    let mut paths = Vec::new();
                    flatten(&item.tree, &mut prefix, &mut paths);
                    for (name, mut path) in paths {
                        // In 2015 a `use` path starts at the crate root.
                        let start = path.first().map(String::as_str);
                        if crate_relative && !matches!(start, Some("crate" | "self" | "super")) {
                            if start == Some(EXTERN) {
                                path.remove(0);
                            }
                            path.insert(0, "crate".to_owned());
                        }
                        out.push(Binding {
                            name,
                            path,
                            vis: item.vis.clone(),
                        });
                    }
                },
                Item::ExternCrate(e) => {
                    let bound = e.rename.as_ref().map_or(&e.ident, |(_, rename)| rename);
                    let path = if e.ident == "self" {
                        vec!["crate".to_owned()]
                    } else {
                        vec![EXTERN.to_owned(), e.ident.to_string()]
                    };
                    out.push(Binding {
                        name: Some(bound.to_string()),
                        path,
                        vis: e.vis.clone(),
                    });
                },
                _ => {},
            }
        }
        out
    }

    fn graph(&mut self) -> Option<&CrateGraph> {
        if self.graph.is_none() {
            let mut warnings = Vec::new();
            let graph = crate_graph(&self.manifest, &mut |w| warnings.push(w));
            self.warnings.extend(warnings);
            self.graph = Some(graph);
        }
        self.graph.as_ref().and_then(Option::as_ref)
    }

    fn items(&mut self, dir: &Path) -> Option<Rc<Vec<SourceItem>>> {
        if let Some(items) = self.sources.get(dir) {
            return Some(Rc::clone(items));
        }
        let graph = self.graph()?;
        let root = graph.root(dir)?.to_path_buf();
        let features = graph.features(dir).cloned();
        let items = match crate_items_with(&root, features.as_ref()) {
            Ok(items) => Rc::new(items),
            Err(error) => {
                self.warnings
                    .push(format!("skipping dependency {}: {error}", dir.display()));
                Rc::new(Vec::new())
            },
        };
        self.sources.insert(dir.to_path_buf(), Rc::clone(&items));
        Some(items)
    }
}

fn root(krate: PathBuf) -> Scope {
    Scope {
        krate,
        module: Vec::new(),
    }
}

/// The name of a struct, enum or type alias.
#[must_use]
pub fn type_name(item: &Item) -> Option<String> {
    match item {
        Item::Struct(s) => Some(s.ident.to_string()),
        Item::Enum(e) => Some(e.ident.to_string()),
        Item::Type(t) => Some(t.ident.to_string()),
        _ => None,
    }
}

/// The module a name must be visible from to come through globs written in `a` and `b`: their
/// deepest common module, since visibility is a module-prefix test.
fn narrowest(a: &Scope, b: &Scope) -> Scope {
    if a.krate != b.krate {
        // No crate lives at the empty path, so only `pub` names pass.
        return root(PathBuf::new());
    }
    let module = a
        .module
        .iter()
        .zip(&b.module)
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.clone())
        .collect();
    Scope {
        krate: a.krate.clone(),
        module,
    }
}

fn item_vis(item: &Item) -> Option<&Visibility> {
    match item {
        Item::Struct(s) => Some(&s.vis),
        Item::Enum(e) => Some(&e.vis),
        Item::Type(t) => Some(&t.vis),
        Item::Mod(m) => Some(&m.vis),
        _ => None,
    }
}

/// Whether an item of `holder` with visibility `vis` (`None`: private) is visible from `from`.
fn visible(vis: Option<&Visibility>, holder: &Scope, from: &Scope) -> bool {
    if matches!(vis, Some(Visibility::Public(_))) {
        return true;
    }
    if holder.krate != from.krate {
        return false;
    }
    let mut within = holder.module.clone();
    if let Some(Visibility::Restricted(restricted)) = vis {
        for (index, segment) in restricted.path.segments.iter().enumerate() {
            match segment.ident.to_string().as_str() {
                "crate" if index == 0 => within.clear(),
                "self" if index == 0 => {},
                "super" => {
                    within.pop();
                },
                name => {
                    if index == 0 {
                        within.clear();
                    }
                    within.push(name.to_owned());
                },
            }
        }
    }
    from.module.starts_with(&within)
}

/// `(name bound, path)` for each name a `use` tree binds, `None` for a glob.
fn flatten(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<(Option<String>, Vec<String>)>) {
    let path_to = |prefix: &[String], ident: &syn::Ident| {
        let mut path = prefix.to_vec();
        if ident != "self" {
            path.push(ident.to_string());
        }
        path
    };
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten(&p.tree, prefix, out);
            prefix.pop();
        },
        UseTree::Name(n) => {
            let path = path_to(prefix, &n.ident);
            out.push((path.last().cloned(), path));
        },
        UseTree::Rename(r) if r.rename != "_" => {
            out.push((Some(r.rename.to_string()), path_to(prefix, &r.ident)));
        },
        UseTree::Rename(_) => {},
        UseTree::Glob(_) => out.push((None, prefix.clone())),
        UseTree::Group(g) => {
            for tree in &g.items {
                flatten(tree, prefix, out);
            }
        },
    }
}
