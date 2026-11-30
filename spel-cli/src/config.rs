//! `spel.toml` config file discovery and parsing.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const CONFIG_FILENAME: &str = "spel.toml";

#[derive(Debug, Deserialize)]
pub struct SpelConfig {
    /// Single program shorthand: `[program]`
    pub program: Option<ProgramConfig>,
    /// Named programs: `[programs.<name>]`
    pub programs: Option<HashMap<String, ProgramConfig>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProgramConfig {
    /// The deployed program's header account, base58 or hex.
    ///
    /// Since LEZ v0.2.5 this — not the image id — is what identifies a program on
    /// chain, and it is chosen at deploy time rather than derived from the
    /// binary, so it has to be recorded per deployment: `spel deploy` writes it
    /// here ([`record_address`]); `spel upgrade` keeps it.
    pub address: Option<String>,
    pub idl: Option<String>,
    /// The packaged program binary: what `spel deploy` / `spel upgrade` upload and
    /// `program-info --verify` compares by default, and what a privacy-preserving call
    /// proves with when it is the deployed code (else the code is loaded from the
    /// chain). A public transaction needs just `address`.
    pub binary: Option<String>,
    /// The program's core crate, which `spel generate-idl` reads when no `<CRATE_DIR>` is given.
    pub core: Option<String>,
    /// `spel generate-idl` settings: `[programs.<name>.idl-gen]`. Command-line flags win.
    #[serde(rename = "idl-gen")]
    pub idl_gen: Option<IdlGenConfig>,
}

/// `[programs.<name>.idl-gen]`: the names `spel generate-idl` reads from the core crate.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdlGenConfig {
    pub message: Option<String>,
    /// One state type, or a list for a program that stores several untagged ones.
    pub state: Option<OneOrMany>,
    pub events: Option<String>,
    pub namespace: Option<String>,
}

/// A string or a list of strings.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(one) => vec![one],
            Self::Many(many) => many,
        }
    }
}

impl SpelConfig {
    /// Walk up from `start_dir` looking for `spel.toml`.
    /// Returns `None` if no config file is found.
    pub fn discover(start_dir: &Path) -> Option<(PathBuf, SpelConfig)> {
        let mut dir = start_dir.to_path_buf();
        loop {
            let candidate = dir.join(CONFIG_FILENAME);
            if candidate.is_file() {
                match Self::load(&candidate) {
                    Ok(config) => return Some((candidate, config)),
                    Err(e) => {
                        eprintln!("❌ Error reading {}: {}", candidate.display(), e);
                        std::process::exit(1);
                    },
                }
            }
            if !dir.pop() {
                return None;
            }
        }
    }

    /// Load and parse a `spel.toml` file at the given path.
    ///
    /// # Errors
    ///
    /// When the file can't be read, isn't valid TOML, or has both `[program]` and `[programs]`.
    pub fn load(path: &Path) -> Result<SpelConfig, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
        let config: SpelConfig = toml::from_str(&content)
            .map_err(|e| format!("invalid TOML in '{}': {}", path.display(), e))?;
        config.validate(path)?;
        Ok(config)
    }

    /// Check that `[program]` and `[programs]` are not both present.
    fn validate(&self, path: &Path) -> Result<(), String> {
        let has_program = self.program.is_some();
        let has_programs = self.programs.as_ref().is_some_and(|p| !p.is_empty());
        if has_program && has_programs {
            return Err(format!(
                "invalid config in '{}': [program] and [programs] are mutually exclusive. \
                 Use [program] for single-program projects or [programs.<name>] for multi-program.",
                path.display()
            ));
        }
        Ok(())
    }

    /// Resolve which program config to use.
    ///
    /// - `name = Some("x")` → look up `[programs.x]`
    /// - `name = None` + `[program]` exists → use it
    /// - `name = None` + exactly one `[programs.x]` → use it
    /// - `name = None` + multiple `[programs]` → error
    ///
    /// # Errors
    ///
    /// When `name` isn't a `[programs]` entry, or no name is given and the file has no program or
    /// several.
    pub fn resolve_program(&self, name: Option<&str>) -> Result<&ProgramConfig, String> {
        if let Some(name) = name {
            // Explicit name: must be in [programs.<name>]
            if let Some(programs) = &self.programs {
                if let Some(cfg) = programs.get(name) {
                    return Ok(cfg);
                }
                let available: Vec<&str> = programs.keys().map(|s| s.as_str()).collect();
                return Err(format!(
                    "program '{}' not found in spel.toml. Available: {}",
                    name,
                    available.join(", ")
                ));
            }
            return Err(format!(
                "program '{}' not found: spel.toml has no [programs] section",
                name
            ));
        }

        // No name given: auto-resolve
        if let Some(ref cfg) = self.program {
            return Ok(cfg);
        }
        if let Some(programs) = &self.programs {
            let mut values = programs.values();
            if let (Some(only), None) = (values.next(), values.next()) {
                return Ok(only);
            }
            if programs.is_empty() {
                return Err("spel.toml has no programs defined".to_string());
            }
            let available: Vec<&str> = programs.keys().map(|s| s.as_str()).collect();
            return Err(format!(
                "multiple programs in spel.toml — specify one with --program <name>. Available: {}",
                available.join(", ")
            ));
        }
        Err("spel.toml has no [program] or [programs] section".to_string())
    }

    /// Check if a name matches a program entry in the config.
    pub fn has_program(&self, name: &str) -> bool {
        self.programs.as_ref().is_some_and(|p| p.contains_key(name))
    }

    /// The entry whose `binary` is the file `binary` (paths relative to `config_dir`), which a
    /// deploy of that file records its address in.
    ///
    /// `None` when no entry has it. When several do, `selected` (the `--program` name) picks one
    /// of them; otherwise it's an error naming them.
    ///
    /// # Errors
    /// If several entries have this binary and `selected` isn't one of them.
    pub fn entry_for_binary(
        &self,
        config_dir: &Path,
        binary: &Path,
        selected: Option<&str>,
    ) -> Result<Option<Entry>, String> {
        let is_it = |program: &ProgramConfig| {
            program
                .binary
                .as_ref()
                .is_some_and(|b| same_file(&config_dir.join(b), binary))
        };
        if let Some(program) = &self.program {
            return Ok(is_it(program).then_some(Entry::Single));
        }
        let mut names: Vec<&String> = self
            .programs
            .iter()
            .flatten()
            .filter(|(_, program)| is_it(program))
            .map(|(name, _)| name)
            .collect();
        names.sort();
        match names.as_slice() {
            [] => Ok(None),
            [name] => Ok(Some(Entry::Named((*name).clone()))),
            _ => match selected.filter(|s| names.iter().any(|n| n == s)) {
                Some(name) => Ok(Some(Entry::Named(name.to_owned()))),
                None => Err(format!(
                    "programs {} in spel.toml all have this binary; pass --program <name>",
                    names
                        .iter()
                        .map(|n| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            },
        }
    }
}

/// A program entry of `spel.toml`: `[program]`, or `[programs.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Single,
    Named(String),
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Single => write!(f, "[program]"),
            Self::Named(name) => write!(f, "[programs.{name}]"),
        }
    }
}

/// Whether `a` and `b` are the same file: by their canonical paths, or as written when either
/// doesn't exist.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Set `entry`'s `address` in the `spel.toml` at `path`, keeping the rest of the file (comments,
/// order, alignment) as it is. Returns the address it replaced, if any.
///
/// # Errors
/// If the file can't be read, parsed or written, or has no such entry.
pub fn record_address(path: &Path, entry: &Entry, address: &str) -> Result<Option<String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read '{}': {e}", path.display()))?;
    let (text, previous) = set_address(&text, entry, address)?;
    std::fs::write(path, text).map_err(|e| format!("cannot write '{}': {e}", path.display()))?;
    Ok(previous)
}

/// [`record_address`] on the file's text: the new text and the address replaced.
///
/// An existing `address` gets the new value, keeping its trailing comment. Otherwise the key
/// goes where a commented `# address = …` placeholder is (the scaffold's), replacing it, else
/// first in the table.
fn set_address(
    text: &str,
    entry: &Entry,
    address: &str,
) -> Result<(String, Option<String>), String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("invalid TOML: {e}"))?;
    let table = match entry {
        Entry::Single => doc.get_mut("program"),
        Entry::Named(name) => doc
            .get_mut("programs")
            .and_then(|programs| programs.get_mut(name.as_str())),
    }
    .and_then(toml_edit::Item::as_table_mut)
    .ok_or_else(|| format!("spel.toml has no {entry} table"))?;

    if let Some(item) = table.get_mut("address") {
        let old = item.as_value().ok_or("`address` isn't a value")?;
        let previous = old.as_str().map(str::to_owned);
        let decor = old.decor().clone();
        let mut new = toml_edit::Value::from(address);
        *new.decor_mut() = decor;
        *item = toml_edit::Item::Value(new);
        return Ok((doc.to_string(), previous));
    }

    let is_placeholder = |line: &str| {
        let line = line.trim_start();
        line.strip_prefix('#').is_some_and(|rest| {
            rest.trim_start()
                .strip_prefix("address")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        })
    };
    let mut entries: Vec<(toml_edit::Key, toml_edit::Item)> = table
        .iter()
        .map(|(key, _)| key.to_owned())
        .collect::<Vec<_>>()
        .iter()
        .filter_map(|key| table.get_key_value(key))
        .map(|(key, item)| (key.clone(), item.clone()))
        .collect();
    // The placeholder is a comment line in the decor before the key after it.
    let at = entries.iter_mut().position(|(key, _)| {
        let decor = key.leaf_decor_mut();
        let Some(prefix) = decor.prefix().and_then(|p| p.as_str()).map(str::to_owned) else {
            return false;
        };
        if !prefix.lines().any(is_placeholder) {
            return false;
        }
        let kept: String = prefix
            .split_inclusive('\n')
            .filter(|line| !is_placeholder(line))
            .collect();
        decor.set_prefix(kept);
        true
    });
    let at = at.unwrap_or(0);
    table.clear();
    for (i, (key, item)) in entries.into_iter().enumerate() {
        if i == at {
            table.insert("address", toml_edit::value(address));
        }
        table.insert_formatted(&key, item);
    }
    if table.is_empty() {
        table.insert("address", toml_edit::value(address));
    }
    // A placeholder with no key after it in the table (its last line) isn't in any key's decor:
    // it trails the table, in the next header's or the document's. Drop it from the text.
    Ok((
        drop_placeholders(&doc.to_string(), entry, is_placeholder),
        None,
    ))
}

/// `text` without the placeholder lines in `entry`'s table: from its header to the next one.
fn drop_placeholders(text: &str, entry: &Entry, is_placeholder: impl Fn(&str) -> bool) -> String {
    let wanted = match entry {
        Entry::Single => "program".to_owned(),
        Entry::Named(name) => format!("programs.{name}"),
    };
    // A header's path with its spacing and quotes removed: `[ programs."x" ]` → `programs.x`.
    let header = |line: &str| {
        let line = line.trim();
        let inner = line.strip_prefix('[')?.split(']').next()?;
        // An array of tables (`[[x]]`) also ends the section; it's never an entry.
        Some(if line.starts_with("[[") {
            String::new()
        } else {
            inner.replace([' ', '\t', '"', '\''], "")
        })
    };
    let mut inside = false;
    text.split_inclusive('\n')
        .filter(|line| {
            if let Some(path) = header(line) {
                inside = path == wanted;
                return true;
            }
            !(inside && is_placeholder(line))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parse_single_program() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[program]
idl = "my-project-idl.json"
binary = "target/my_project.bin"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        let prog = config.resolve_program(None).unwrap();
        assert_eq!(prog.idl.as_deref(), Some("my-project-idl.json"));
        assert_eq!(prog.binary.as_deref(), Some("target/my_project.bin"));
    }

    #[test]
    fn parse_multi_program() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[programs.game]
idl = "game-idl.json"
binary = "target/game.bin"

[programs.nft]
idl = "nft-idl.json"
binary = "target/nft.bin"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();

        let game = config.resolve_program(Some("game")).unwrap();
        assert_eq!(game.idl.as_deref(), Some("game-idl.json"));

        let nft = config.resolve_program(Some("nft")).unwrap();
        assert_eq!(nft.idl.as_deref(), Some("nft-idl.json"));
    }

    #[test]
    fn multi_program_auto_select_single() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[programs.only_one]
idl = "only.json"
binary = "only.bin"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        let prog = config.resolve_program(None).unwrap();
        assert_eq!(prog.idl.as_deref(), Some("only.json"));
    }

    #[test]
    fn multi_program_no_name_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[programs.a]
idl = "a.json"

[programs.b]
idl = "b.json"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        let err = config.resolve_program(None).unwrap_err();
        assert!(err.contains("--program <name>"));
        assert!(err.contains("a"));
        assert!(err.contains("b"));
    }

    #[test]
    fn unknown_program_name_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[programs.game]
idl = "game.json"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        let err = config.resolve_program(Some("nope")).unwrap_err();
        assert!(err.contains("nope"));
        assert!(err.contains("game"));
    }

    #[test]
    fn mutual_exclusion_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[program]
idl = "single.json"

[programs.multi]
idl = "multi.json"
"#,
        )
        .unwrap();

        let err = SpelConfig::load(&config_path).unwrap_err();
        assert!(err.contains("mutually exclusive"));
    }

    #[test]
    fn has_program_check() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[programs.game]
idl = "game.json"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        assert!(config.has_program("game"));
        assert!(!config.has_program("nope"));
    }

    #[test]
    fn parse_idl_gen_settings() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[programs.token]
core = "programs/token/core"

[programs.token.idl-gen]
message = "Message"
state = "TokenState"
events = "event"

[programs.oracle.idl-gen]
state = ["PriceObservations", "OraclePrice"]
namespace = "oracle"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        let token = config.resolve_program(Some("token")).unwrap();
        assert_eq!(token.core.as_deref(), Some("programs/token/core"));
        let gen = token.idl_gen.clone().unwrap();
        assert_eq!(gen.message.as_deref(), Some("Message"));
        assert_eq!(gen.state.unwrap().into_vec(), ["TokenState"]);
        assert_eq!(gen.events.as_deref(), Some("event"));

        let oracle = config.resolve_program(Some("oracle")).unwrap();
        let gen = oracle.idl_gen.clone().unwrap();
        assert_eq!(
            gen.state.unwrap().into_vec(),
            ["PriceObservations", "OraclePrice"]
        );
        assert_eq!(gen.namespace.as_deref(), Some("oracle"));
    }

    #[test]
    fn a_misspelled_idl_gen_key_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(&config_path, "[program.idl-gen]\nstates = \"S\"\n").unwrap();
        let err = SpelConfig::load(&config_path).unwrap_err();
        assert!(err.contains("states"), "{err}");
    }

    #[test]
    fn parse_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(&config_path, "").unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        assert!(config.resolve_program(None).is_err());
    }

    #[test]
    fn parse_partial_config() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[program]
idl = "foo.json"
"#,
        )
        .unwrap();

        let config = SpelConfig::load(&config_path).unwrap();
        let prog = config.resolve_program(None).unwrap();
        assert_eq!(prog.idl.as_deref(), Some("foo.json"));
        assert_eq!(prog.binary.as_deref(), None);
    }

    #[test]
    fn parse_malformed_toml_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(&config_path, "this is not valid toml [[[").unwrap();

        let result = SpelConfig::load(&config_path);
        assert!(result.is_err());
    }

    #[test]
    fn discover_walks_up() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("spel.toml");
        fs::write(
            &config_path,
            r#"
[program]
idl = "found.json"
"#,
        )
        .unwrap();

        let subdir = dir.path().join("sub/deep");
        fs::create_dir_all(&subdir).unwrap();

        let result = SpelConfig::discover(&subdir);
        assert!(result.is_some());
        let (path, config) = result.unwrap();
        assert_eq!(path, config_path);
        let prog = config.resolve_program(None).unwrap();
        assert_eq!(prog.idl.as_deref(), Some("found.json"));
    }

    #[test]
    fn discover_returns_none_when_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let result = SpelConfig::discover(dir.path());
        assert!(result.is_none());
    }

    const SCAFFOLD: &str = r#"# demo: a spel project.

[programs.demo]
# address = ""
idl    = "demo-idl.json"   # the IDL
binary = "demo.bin"
"#;

    #[test]
    fn the_address_takes_the_placeholders_place() {
        let (text, previous) =
            set_address(SCAFFOLD, &Entry::Named("demo".into()), "Addr1").unwrap();
        assert_eq!(previous, None);
        assert_eq!(
            text,
            "# demo: a spel project.\n\n[programs.demo]\naddress = \"Addr1\"\nidl    = \"demo-idl.json\"   # the IDL\nbinary = \"demo.bin\"\n"
        );
    }

    #[test]
    fn an_existing_address_is_replaced_in_place() {
        let text = "[programs.a]\naddress = \"Old\"   # deployed\nidl = \"a.json\"\n\n[programs.b]\naddress = \"B\"\n";
        let (text, previous) = set_address(text, &Entry::Named("a".into()), "New").unwrap();
        assert_eq!(previous.as_deref(), Some("Old"));
        assert_eq!(
            text,
            "[programs.a]\naddress = \"New\"   # deployed\nidl = \"a.json\"\n\n[programs.b]\naddress = \"B\"\n"
        );
    }

    #[test]
    fn without_a_placeholder_the_address_goes_first() {
        let text = "[program]\nidl = \"p.json\"\nbinary = \"p.bin\"\n";
        let (text, _) = set_address(text, &Entry::Single, "Addr").unwrap();
        assert_eq!(
            text,
            "[program]\naddress = \"Addr\"\nidl = \"p.json\"\nbinary = \"p.bin\"\n"
        );
    }

    #[test]
    fn a_placeholder_on_the_tables_last_line_is_dropped() {
        let text =
            "[programs.a]\nidl = \"a.json\"\n# address = \"\"\n\n[programs.b]\n# address = \"\"\n";
        let (text, _) = set_address(text, &Entry::Named("a".into()), "A").unwrap();
        // a's placeholder is gone; b's, another table's, stays.
        assert_eq!(
            text,
            "[programs.a]\naddress = \"A\"\nidl = \"a.json\"\n\n[programs.b]\n# address = \"\"\n"
        );
        let text = "[program]\nidl = \"p.json\"\n# address = \"\"\n";
        let (text, _) = set_address(text, &Entry::Single, "P").unwrap();
        assert_eq!(text, "[program]\naddress = \"P\"\nidl = \"p.json\"\n");
    }

    #[test]
    fn a_missing_entry_is_an_error() {
        let err = set_address(SCAFFOLD, &Entry::Named("other".into()), "A").unwrap_err();
        assert!(err.contains("[programs.other]"), "{err}");
    }

    #[test]
    fn the_entry_is_found_by_its_binary() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), b"a").unwrap();
        fs::write(dir.path().join("b.bin"), b"b").unwrap();
        let config: SpelConfig = toml::from_str(
            "[programs.a]\nbinary = \"a.bin\"\n[programs.a2]\nbinary = \"./a.bin\"\n[programs.b]\nbinary = \"b.bin\"\n",
        )
        .unwrap();
        let find = |file: &str, selected| {
            config.entry_for_binary(dir.path(), &dir.path().join(file), selected)
        };
        assert_eq!(find("b.bin", None), Ok(Some(Entry::Named("b".into()))));
        assert_eq!(find("c.bin", None), Ok(None));
        // Two entries share a.bin: --program picks one, else it's ambiguous.
        assert_eq!(
            find("a.bin", Some("a2")),
            Ok(Some(Entry::Named("a2".into())))
        );
        assert!(find("a.bin", None).unwrap_err().contains("a, a2"));
        assert!(find("a.bin", Some("b")).is_err());
    }
}
