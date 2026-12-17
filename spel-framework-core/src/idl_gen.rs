//! Generates an IDL from a program's core crate, with no annotations in the program.
//!
//! The caller names the three things a client needs: the message enum, the state type (or
//! types) and the module holding the events (`spel generate-idl programs/token/core --message
//! Message --state TokenState --events event`). Each can instead be marked in the crate with
//! an inert attribute from `spel-attrs`: `#[message]` on the enum, `#[state]` on the state
//! types, `#[event]` on the trait the events implement. Everything else is read from plain Rust
//! types: the enum's variant order gives the Borsh tags, doc comments become help, and every
//! struct or enum those types reference is described, from the crate, its path dependencies,
//! or the dependency an import names.
//!
//! A name that doesn't exist is an error, so a rename breaks generation instead of silently
//! dropping a type.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use syn::{Attribute, Fields, Item, Type};

use crate::idl::{
    event_selector, IdlEnumVariant, IdlEvent, IdlField, IdlMessage, IdlType, IdlTypeDef, SpelIdl,
    IDL_VERSION,
};
use crate::imports::{type_name, Definition, Imports, Scope};
use crate::source::{crate_items, SourceItem};

/// What to read from the crate.
#[derive(Debug, Clone, Default)]
pub struct GenOptions {
    /// The core crate's directory (holding `Cargo.toml`, the library at `[lib] path` or
    /// `src/lib.rs`).
    pub crate_dir: PathBuf,
    /// The external message enum, e.g. `Message`. `None`: the enum the crate marks
    /// `#[message]`.
    pub message: Option<String>,
    /// The actor state types, usually one (e.g. `TokenState`); several for a program that
    /// stores different untagged structs on different actors. They become the IDL's
    /// `state_types`, in this order, without duplicates. Empty: the crate's `#[state]` markers,
    /// in declaration order.
    pub states: Vec<String>,
    /// The module holding the event structs, e.g. `event` (nested: `a::b`). `None`: the impls
    /// of the traits the crate marks `#[event]`, or no events if none is marked.
    pub events: Option<String>,
    /// The program name and event namespace. Defaults to the crate name without `_core`.
    pub namespace: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum IdlGenError {
    #[error("{0}")]
    Source(String),
    #[error("{crate_dir}: no {kind} named `{name}` in the crate")]
    NotFound {
        crate_dir: String,
        kind: &'static str,
        name: String,
    },
    #[error("`{name}` is not an enum; --message names the program's message enum")]
    MessageNotEnum { name: String },
    #[error(
        "no message enum: pass --message, set `message` in spel.toml's [idl-gen], or mark the \
         enum #[message]"
    )]
    NoMessage,
    #[error("several enums are marked #[message] ({names}); mark only the external one")]
    SeveralMessages { names: String },
    #[error("`{name}` has {count} variants; a Borsh tag holds at most 256")]
    TooManyVariants { name: String, count: usize },
    #[error("no events in module `{module}`: expected `impl <Trait> for <Struct> {{ const NAME: &str = \"..\"; }}`")]
    NoEvents { module: String },
    #[error("nothing implements `{trait_name}`, marked #[event]")]
    UnimplementedEventTrait { trait_name: String },
    #[error(
        "`impl {trait_name} for {struct_name}` has no `const NAME: &str = \"..\"`; an event's name \
         must be a string literal"
    )]
    EventWithoutName {
        trait_name: String,
        struct_name: String,
    },
    #[error("two events are named `{name}`; their selectors would collide")]
    DuplicateEvent { name: String },
    #[error(
        "type `{name}` (used by `{used_by}`) is not defined in the crate or its path dependencies, \
         and no import leads to its definition"
    )]
    UnknownType { name: String, used_by: String },
    #[error(
        "two types are named `{name}`: {first} and {second}. An IDL names a type by its last path \
         segment, so rename one"
    )]
    SameName {
        name: String,
        first: String,
        second: String,
    },
    #[error("cannot describe `{ty}` (in `{used_by}`): {reason}")]
    Unsupported {
        ty: String,
        used_by: String,
        reason: &'static str,
    },
}

/// Generate the IDL described by `options`. `on_warning` hears about dependency crates that
/// could not be read; their types are then missing, which an unknown-type error names.
///
/// # Errors
/// See [`IdlGenError`].
pub fn generate_idl<F: FnMut(String)>(
    options: &GenOptions,
    mut on_warning: F,
) -> Result<SpelIdl, IdlGenError> {
    let mut imports = Imports::new(options.crate_dir.join("Cargo.toml"));
    let idl = generate(options, &mut imports, &mut on_warning);
    for warning in imports.take_warnings() {
        on_warning(warning);
    }
    idl
}

fn generate<F: FnMut(String)>(
    options: &GenOptions,
    imports: &mut Imports,
    on_warning: &mut F,
) -> Result<SpelIdl, IdlGenError> {
    let crate_dir = &options.crate_dir;
    let own = Rc::new(crate_items(crate_dir).map_err(IdlGenError::Source)?);
    let namespace = match &options.namespace {
        Some(namespace) => namespace.clone(),
        None => default_namespace(crate_dir).map_err(IdlGenError::Source)?,
    };

    let own_dir = canonical(crate_dir);
    let mut index = TypeIndex::default();
    index.add(&own_dir, &own);
    imports.add_source(own_dir.clone(), Rc::clone(&own));
    let mut local = HashSet::from([own_dir.clone()]);
    let graph = crate::dep_walk::resolve_dep_graph(crate_dir, false, on_warning);
    for dir in &graph.transitive_dirs {
        match crate_items(dir) {
            Ok(items) => {
                let dir = canonical(dir);
                let items = Rc::new(items);
                index.add(&dir, &items);
                imports.add_source(dir.clone(), items);
                local.insert(dir);
            },
            Err(error) => {
                on_warning(format!("skipping dependency {}: {error}", dir.display()));
                // Read once: an import reaching it must not warn again.
                imports.add_source(canonical(dir), Rc::new(Vec::new()));
            },
        }
    }

    let not_found = |kind, name: &str| IdlGenError::NotFound {
        crate_dir: crate_dir.display().to_string(),
        kind,
        name: name.to_owned(),
    };

    let mut collector = Collector::new(&index, imports, &local);

    // A named message enum wins; without one, the crate's `#[message]` marker says.
    let marked_messages = marked(&own, "message");
    let message_name = match (&options.message, marked_messages.as_slice()) {
        (Some(named), markers) => {
            if !markers.is_empty() && markers != [named.clone()] {
                on_warning(format!(
                    "using the named message enum `{named}`, not the #[message] marker ({})",
                    markers.join(", ")
                ));
            }
            named.clone()
        },
        (None, [one]) => one.clone(),
        (None, []) => return Err(IdlGenError::NoMessage),
        (None, several) => {
            return Err(IdlGenError::SeveralMessages {
                names: several.join(", "),
            })
        },
    };
    let (message_enum, message_scope) = match index.own_definition(&message_name) {
        Some(Definition {
            item: Item::Enum(e),
            scope,
        }) => (e, scope),
        Some(_) => {
            return Err(IdlGenError::MessageNotEnum {
                name: message_name.clone(),
            })
        },
        None => return Err(not_found("enum", &message_name)),
    };
    if message_enum.variants.len() > 256 {
        return Err(IdlGenError::TooManyVariants {
            name: message_name.clone(),
            count: message_enum.variants.len(),
        });
    }
    let mut messages = Vec::new();
    for (tag, variant) in (0_u8..=u8::MAX).zip(&message_enum.variants) {
        let used_by = format!("{message_name}::{}", variant.ident);
        messages.push(IdlMessage {
            name: variant.ident.to_string(),
            tag,
            docs: docs(&variant.attrs),
            fields: collector.fields(&variant.fields, &used_by, message_scope)?,
        });
    }

    // Named state types win; without any, the crate's `#[state]` markers say.
    let marked_states = marked(&own, "state");
    let (named, source) = if options.states.is_empty() {
        (&marked_states, "#[state]")
    } else {
        let mut explicit = options.states.clone();
        explicit.sort();
        explicit.dedup();
        let mut markers = marked_states.clone();
        markers.sort();
        if !marked_states.is_empty() && explicit != markers {
            on_warning(format!(
                "using the named state types ({}), not the #[state] markers ({})",
                options.states.join(", "),
                marked_states.join(", ")
            ));
        }
        (&options.states, "--state")
    };
    let mut state_types: Vec<String> = Vec::new();
    for name in named {
        if state_types.contains(name) {
            continue;
        }
        let Some(definition) = index.own_definition(name) else {
            return Err(not_found("type", name));
        };
        collector.queue(definition.clone(), source)?;
        state_types.push(name.clone());
    }

    // A named events module wins; without one, the impls of the crate's `#[event]` traits.
    let event_traits = marked(&own, "event");
    let found = match &options.events {
        Some(module) => {
            let path: Vec<String> = module.split("::").map(str::to_owned).collect();
            let found = module_events(&own, &path);
            if found.is_empty() {
                return Err(IdlGenError::NoEvents {
                    module: module.clone(),
                });
            }
            let mut named: Vec<&str> = found.iter().map(|e| e.struct_name.as_str()).collect();
            named.sort_unstable();
            let marker_impls = trait_impls(&own, &event_traits);
            let mut markers: Vec<&str> = marker_impls
                .iter()
                .map(|i| i.struct_name.as_str())
                .collect();
            markers.sort_unstable();
            if !event_traits.is_empty() && named != markers {
                on_warning(format!(
                    "using the events in module `{module}`, not the impls of the #[event] trait ({})",
                    event_traits.join(", ")
                ));
            }
            found
        },
        None => marked_events(&own, &event_traits)?,
    };
    let source = if options.events.is_some() {
        "--events"
    } else {
        "#[event]"
    };
    let mut events: Vec<IdlEvent> = Vec::new();
    for event in found {
        if events.iter().any(|e| e.name == event.name) {
            return Err(IdlGenError::DuplicateEvent { name: event.name });
        }
        let scope = Scope {
            krate: own_dir.clone(),
            module: event.module,
        };
        let type_ = collector.idl_type(&event.ty, source, 0, &scope, &Arguments::default())?;
        events.push(IdlEvent {
            selector: event_selector(&namespace, &event.name),
            name: event.name,
            type_,
        });
    }

    let types = collector.finish()?;
    Ok(SpelIdl {
        version: IDL_VERSION.to_owned(),
        name: namespace,
        messages,
        state_types,
        events,
        types,
    })
}

/// The structs and enums of the crate marked `#[<marker>]` or `#[spel_attrs::<marker>]`, in
/// declaration order (a module's items where its `mod` is declared). A marker inside
/// `#[cfg_attr(<predicate>, …)]` counts whatever the predicate, so a crate can keep `spel-attrs`
/// behind a feature its guest never enables. A marker imported under another name isn't
/// recognized.
fn marked(items: &[SourceItem], marker: &str) -> Vec<String> {
    let is_marker_path = |path: &syn::Path| {
        let path: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        match path.as_slice() {
            [name] => name == marker,
            [krate, name] => krate == "spel_attrs" && name == marker,
            _ => false,
        }
    };
    let is_marker = |attr: &Attribute| {
        if attr.path().is_ident("cfg_attr") {
            // `cfg_attr(predicate, attr, …)`: the attributes after the predicate.
            return attr
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .is_ok_and(|metas| metas.iter().skip(1).any(|meta| is_marker_path(meta.path())));
        }
        is_marker_path(attr.path())
    };
    items
        .iter()
        .filter_map(|source| match &source.item {
            Item::Struct(s) if s.attrs.iter().any(is_marker) => Some(s.ident.to_string()),
            Item::Enum(e) if e.attrs.iter().any(is_marker) => Some(e.ident.to_string()),
            Item::Trait(t) if t.attrs.iter().any(is_marker) => Some(t.ident.to_string()),
            _ => None,
        })
        .collect()
}

/// The crate name without a `_core` suffix: `token_core` → `token`.
fn default_namespace(crate_dir: &Path) -> Result<String, String> {
    let manifest = crate_dir.join("Cargo.toml");
    let content = std::fs::read_to_string(&manifest)
        .map_err(|e| format!("cannot read {}: {e}", manifest.display()))?;
    let value: toml::Value = toml::from_str(&content)
        .map_err(|e| format!("cannot parse {}: {e}", manifest.display()))?;
    let name = value
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .ok_or_else(|| format!("{} has no package name", manifest.display()))?;
    Ok(name.strip_suffix("_core").unwrap_or(name).to_owned())
}

/// An event: its name, and the type its impl is for, with the module the impl is in.
struct Event {
    name: String,
    struct_name: String,
    ty: Type,
    module: Vec<String>,
}

/// Every `impl <Trait> for <Struct> { const NAME: &str = ".."; }` in the module at `path`, in
/// source order. Trait impls without such a `NAME` are skipped.
fn module_events(items: &[SourceItem], path: &[String]) -> Vec<Event> {
    items
        .iter()
        .filter(|source| source.module == path)
        .filter_map(|source| match &source.item {
            Item::Impl(imp) if imp.trait_.is_some() => Some(Event {
                name: event_name(imp)?,
                struct_name: last_ident(&imp.self_ty)?,
                ty: (*imp.self_ty).clone(),
                module: source.module.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// An impl of one of the `#[event]` traits.
struct TraitImpl {
    trait_name: String,
    struct_name: String,
    name: Option<String>,
    ty: Type,
    module: Vec<String>,
}

/// Every `impl <Trait> for <Struct>` in the crate whose trait is one of `traits`, in
/// declaration order. The trait is matched by its last path segment.
fn trait_impls(items: &[SourceItem], traits: &[String]) -> Vec<TraitImpl> {
    items
        .iter()
        .filter_map(|source| match &source.item {
            Item::Impl(imp) => {
                let (_, trait_path, _) = imp.trait_.as_ref()?;
                let trait_name = trait_path.segments.last()?.ident.to_string();
                if !traits.contains(&trait_name) {
                    return None;
                }
                Some(TraitImpl {
                    trait_name,
                    struct_name: last_ident(&imp.self_ty)?,
                    name: event_name(imp),
                    ty: (*imp.self_ty).clone(),
                    module: source.module.clone(),
                })
            },
            _ => None,
        })
        .collect()
}

/// The impls of the `#[event]` traits. Each marked trait needs at least one impl, and each impl
/// a literal `NAME`.
fn marked_events(items: &[SourceItem], traits: &[String]) -> Result<Vec<Event>, IdlGenError> {
    let impls = trait_impls(items, traits);
    if let Some(unused) = traits
        .iter()
        .find(|t| !impls.iter().any(|i| &i.trait_name == *t))
    {
        return Err(IdlGenError::UnimplementedEventTrait {
            trait_name: unused.clone(),
        });
    }
    impls
        .into_iter()
        .map(|i| match i.name {
            Some(name) => Ok(Event {
                name,
                struct_name: i.struct_name,
                ty: i.ty,
                module: i.module,
            }),
            None => Err(IdlGenError::EventWithoutName {
                trait_name: i.trait_name,
                struct_name: i.struct_name,
            }),
        })
        .collect()
}

/// The string literal of the impl's `const NAME`.
fn event_name(imp: &syn::ItemImpl) -> Option<String> {
    imp.items.iter().find_map(|item| match item {
        syn::ImplItem::Const(c) if c.ident == "NAME" => string_literal(&c.expr),
        _ => None,
    })
}

fn string_literal(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(s),
            ..
        }) => Some(s.value()),
        _ => None,
    }
}

fn last_ident(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(path) => path.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

/// `///` comments, one line each, trimmed; `None` when there are none.
fn docs(attrs: &[Attribute]) -> Option<String> {
    let lines: Vec<String> = attrs
        .iter()
        .filter(|a| a.path().is_ident("doc"))
        .filter_map(|a| match &a.meta {
            syn::Meta::NameValue(nv) => string_literal(&nv.value),
            _ => None,
        })
        .map(|line| {
            line.strip_prefix(' ')
                .unwrap_or(&line)
                .trim_end()
                .to_owned()
        })
        .collect();
    let text = lines.join("\n").trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Structs, enums and type aliases by name. The program's own crate wins over its
/// dependencies; within a crate the first definition wins.
#[derive(Default)]
struct TypeIndex {
    items: HashMap<String, (Definition, bool)>,
    own_done: bool,
}

impl TypeIndex {
    fn add(&mut self, krate: &Path, items: &[SourceItem]) {
        let own = !self.own_done;
        self.own_done = true;
        for source in items {
            let Some(name) = type_name(&source.item) else {
                continue;
            };
            self.items.entry(name).or_insert_with(|| {
                let scope = Scope {
                    krate: krate.to_path_buf(),
                    module: source.module.clone(),
                };
                let item = source.item.clone();
                (Definition { item, scope }, own)
            });
        }
    }

    fn get(&self, name: &str) -> Option<&Definition> {
        self.items.get(name).map(|(definition, _)| definition)
    }

    fn own_definition(&self, name: &str) -> Option<&Definition> {
        self.items
            .get(name)
            .filter(|(_, own)| *own)
            .map(|(definition, _)| definition)
    }
}

fn canonical(dir: &Path) -> PathBuf {
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
}

/// Walks the types the messages, state and events reference and describes each once.
struct Collector<'a> {
    index: &'a TypeIndex,
    imports: &'a mut Imports,
    /// The crate and its path dependencies, where a bare name is looked up in `index`.
    local: &'a HashSet<PathBuf>,
    pending: VecDeque<(Definition, String)>,
    queued: HashMap<String, Definition>,
    done: BTreeMap<String, IdlTypeDef>,
    /// The aliases being expanded, which their own targets must not find by name.
    expanding: Vec<(Scope, String)>,
}

impl<'a> Collector<'a> {
    fn new(index: &'a TypeIndex, imports: &'a mut Imports, local: &'a HashSet<PathBuf>) -> Self {
        Self {
            index,
            imports,
            local,
            pending: VecDeque::new(),
            queued: HashMap::new(),
            done: BTreeMap::new(),
            expanding: Vec::new(),
        }
    }

    fn queue(&mut self, definition: Definition, used_by: &str) -> Result<(), IdlGenError> {
        let name = definition.name();
        if let Some(first) = self.queued.get(&name) {
            if first.scope == definition.scope {
                return Ok(());
            }
            return Err(IdlGenError::SameName {
                name,
                first: first.location(),
                second: definition.location(),
            });
        }
        self.queued.insert(name, definition.clone());
        self.pending.push_back((definition, used_by.to_owned()));
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<IdlTypeDef>, IdlGenError> {
        while let Some((definition, used_by)) = self.pending.pop_front() {
            let name = definition.name();
            let scope = &definition.scope;
            let def = match &definition.item {
                Item::Struct(s) => IdlTypeDef {
                    name: name.clone(),
                    kind: "struct".to_owned(),
                    fields: self.fields(&s.fields, &name, scope)?,
                    variants: vec![],
                },
                Item::Enum(e) => {
                    let mut variants = Vec::new();
                    for variant in &e.variants {
                        let used_by = format!("{name}::{}", variant.ident);
                        variants.push(IdlEnumVariant {
                            name: variant.ident.to_string(),
                            fields: self.fields(&variant.fields, &used_by, scope)?,
                        });
                    }
                    IdlTypeDef {
                        name: name.clone(),
                        kind: "enum".to_owned(),
                        fields: vec![],
                        variants,
                    }
                },
                // Aliases are resolved where they are used and never need a definition.
                _ => return Err(IdlGenError::UnknownType { name, used_by }),
            };
            self.done.insert(name, def);
        }
        Ok(self.done.into_values().collect())
    }

    fn fields(
        &mut self,
        fields: &Fields,
        used_by: &str,
        scope: &Scope,
    ) -> Result<Vec<IdlField>, IdlGenError> {
        let mut out = Vec::new();
        for (position, field) in fields.iter().enumerate() {
            let name = field
                .ident
                .as_ref()
                .map_or_else(|| position.to_string(), ToString::to_string);
            out.push(IdlField {
                name,
                type_: self.idl_type(&field.ty, used_by, 0, scope, &Arguments::default())?,
                docs: docs(&field.attrs),
            });
        }
        Ok(out)
    }

    /// Local crates keep the bare-name lookup so existing IDLs don't change.
    fn lookup(&mut self, path: &syn::Path, name: &str, scope: &Scope) -> Option<Definition> {
        if self.local.contains(&scope.krate) {
            if let Some(definition) = self.index.get(name) {
                let key = (definition.scope.clone(), definition.name());
                if !self.expanding.contains(&key) {
                    return Some(definition.clone());
                }
            }
        }
        self.imports.resolve(path, scope)
    }

    /// `arguments` binds the type parameters of the alias `ty` is the target of.
    fn idl_type(
        &mut self,
        ty: &Type,
        used_by: &str,
        depth: u8,
        scope: &Scope,
        arguments: &Arguments,
    ) -> Result<IdlType, IdlGenError> {
        let unsupported = |reason| IdlGenError::Unsupported {
            ty: quote_type(ty),
            used_by: used_by.to_owned(),
            reason,
        };
        if depth > 16 {
            return Err(unsupported("type aliases nest too deep"));
        }
        match ty {
            Type::Path(path) => {
                let segment = path
                    .path
                    .segments
                    .last()
                    .ok_or_else(|| unsupported("empty path"))?;
                let ident = segment.ident.to_string();
                let bare = path.qself.is_none()
                    && path.path.leading_colon.is_none()
                    && path.path.segments.len() == 1
                    && segment.arguments.is_none();
                if let Some(bound) = arguments.0.get(&ident).filter(|_| bare) {
                    let (ty, scope, arguments) = bound.clone();
                    return self.idl_type(&ty, used_by, depth + 1, &scope, &arguments);
                }
                let first_arg = || match &segment.arguments {
                    syn::PathArguments::AngleBracketed(args) => {
                        args.args.iter().find_map(|arg| match arg {
                            syn::GenericArgument::Type(inner) => Some(inner.clone()),
                            _ => None,
                        })
                    },
                    _ => None,
                };
                match ident.as_str() {
                    "u8" | "u16" | "u32" | "u64" | "u128" | "i8" | "i16" | "i32" | "i64"
                    | "i128" | "bool" => Ok(IdlType::Primitive(ident)),
                    "String" => Ok(IdlType::Primitive("string".to_owned())),
                    "AccountId" => Ok(IdlType::Primitive("account_id".to_owned())),
                    "ProgramId" => Ok(IdlType::Primitive("program_id".to_owned())),
                    // `lee_core::program::PdaSeed`: a newtype over 32 bytes, which is its Borsh.
                    "PdaSeed" => Ok(IdlType::Array {
                        array: (Box::new(IdlType::Primitive("u8".to_owned())), 32),
                    }),
                    "Vec" => {
                        let inner = first_arg().ok_or_else(|| unsupported("Vec without a type"))?;
                        Ok(IdlType::Vec {
                            vec: Box::new(self.idl_type(&inner, used_by, depth, scope, arguments)?),
                        })
                    },
                    "Option" => {
                        let inner =
                            first_arg().ok_or_else(|| unsupported("Option without a type"))?;
                        Ok(IdlType::Option {
                            option: Box::new(
                                self.idl_type(&inner, used_by, depth, scope, arguments)?,
                            ),
                        })
                    },
                    "Box" => {
                        let inner = first_arg().ok_or_else(|| unsupported("Box without a type"))?;
                        self.idl_type(&inner, used_by, depth, scope, arguments)
                    },
                    _ => {
                        let definition =
                            self.lookup(&path.path, &ident, scope).ok_or_else(|| {
                                IdlGenError::UnknownType {
                                    name: ident.clone(),
                                    used_by: used_by.to_owned(),
                                }
                            })?;
                        if let Item::Type(alias) = &definition.item {
                            let bound = alias_arguments(
                                alias,
                                segment,
                                scope,
                                arguments,
                                &definition.scope,
                            )
                            .ok_or_else(|| {
                                unsupported("a generic alias needs a type for each parameter")
                            })?;
                            let target = (*alias.ty).clone();
                            let key = (definition.scope.clone(), definition.name());
                            self.expanding.push(key);
                            let described = self.idl_type(
                                &target,
                                used_by,
                                depth + 1,
                                &definition.scope,
                                &bound,
                            );
                            self.expanding.pop();
                            return described;
                        }
                        let defined = definition.name();
                        self.queue(definition, used_by)?;
                        Ok(IdlType::Defined { defined })
                    },
                }
            },
            Type::Array(array) => {
                let len = match &array.len {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(n),
                        ..
                    }) => n
                        .base10_parse::<usize>()
                        .ok()
                        .ok_or_else(|| unsupported("array length is not a number"))?,
                    _ => return Err(unsupported("array length must be a literal")),
                };
                Ok(IdlType::Array {
                    array: (
                        Box::new(self.idl_type(&array.elem, used_by, depth, scope, arguments)?),
                        len,
                    ),
                })
            },
            _ => Err(unsupported("only paths and arrays are supported")),
        }
    }
}

/// A type an alias parameter is bound to, the scope it was written in and that scope's own
/// bindings.
#[derive(Clone, Default)]
struct Arguments(Rc<HashMap<String, (Type, Scope, Arguments)>>);

/// The alias's type parameters bound to the arguments `segment` gives it, or to their defaults.
/// `None` when one has neither.
fn alias_arguments(
    alias: &syn::ItemType,
    segment: &syn::PathSegment,
    scope: &Scope,
    arguments: &Arguments,
    alias_scope: &Scope,
) -> Option<Arguments> {
    let mut given = match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => args
            .args
            .iter()
            .filter_map(|arg| match arg {
                syn::GenericArgument::Type(ty) => Some(ty.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
    .into_iter();
    let mut bound = HashMap::new();
    for param in alias.generics.type_params() {
        let entry = match given.next() {
            Some(ty) => (ty, scope.clone(), arguments.clone()),
            None => (
                param.default.clone()?,
                alias_scope.clone(),
                Arguments(Rc::new(bound.clone())),
            ),
        };
        bound.insert(param.ident.to_string(), entry);
    }
    Some(Arguments(Rc::new(bound)))
}

fn quote_type(ty: &Type) -> String {
    use quote::ToTokens as _;
    ty.to_token_stream().to_string()
}
