//! Generic IDL-driven CLI library for SPEL programs.
//!
//! Provides:
//! - IDL parsing and type-aware argument handling
//! - Borsh encoding of messages from CLI arguments
//! - PDA computation from raw seeds, and private PDAs
//! - Binary inspection (ProgramId extraction)
//! - Program deployment, upgrade and finalization, and what is deployed (`program-info`)
//! - Transaction lookup (`tx`), multi-wallet signing (`send --export`, `sign`, `submit`)
//!
//! `spel send` delivers a message to an actor; `encode` prints a message's bytes.
//!
//! Use `run()` for a complete CLI entry point, or import individual modules.

pub mod account_inspect;
pub mod cli;
pub mod config;
pub mod deploy;
pub mod exchange;
pub mod generate_idl;
pub mod hex;
pub mod init;
pub mod inspect;
pub mod parse;
pub mod private;
pub mod private_cmds;
pub mod program_info;
pub mod send;
pub mod serialize;
pub mod tx;

use cli::{encode_message, parse_message_args, print_help};
use config::SpelConfig;
use inspect::inspect_binaries;
use spel_framework_core::idl::SpelIdl;
use std::{env, fs, process};

const DEPLOY_HELP: &str = "\
Deploy a program through LEZ's program_loader: create a header account
and the segment accounts the binary needs in the wallet, upload it, and
print the program address (the header account) on stdout.

BINARY defaults to the spel.toml program's `binary`. The new accounts
hold nothing, so --fee-payer must name a funded account in the wallet.
--immutable deploys a program that can never be upgraded.

The address is recorded in the spel.toml entry whose `binary` was
deployed (--program picks one when several share it), keeping the rest
of the file as it is. --no-save leaves spel.toml alone.";

const UPGRADE_HELP: &str = "\
Upload new code for a deployed program, keeping its address: a fresh
segment chain, then the header rewritten to point at it.

The program is --program, or the spel.toml program's `address`; BINARY
defaults to its `binary`. Only the wallet that deployed the program holds
its header's key, and an immutable program can't be upgraded: both are
checked, and a binary that is the deployed code is refused, before
anything is paid. --immutable makes the upgraded program immutable.";

const FINALIZE_HELP: &str = "\
Make a deployed program immutable, keeping its code: it can't be
upgraded afterwards. The program is --program, or the spel.toml
program's `address`. Only the wallet that deployed it can do this.";

/// Run the generic IDL-driven CLI. Call this from your program's main():
///
/// ```no_run
/// #[tokio::main]
/// async fn main() {
///     spel::run().await;
/// }
/// ```
pub async fn run() {
    let args: Vec<String> = env::args().collect();

    let mut idl_path = String::new();
    let mut program_ref: Option<String> = None; // raw --program value
    let mut type_name: Option<String> = None;
    let mut data_hex: Option<String> = None;
    let mut inspect_format: Option<String> = None;
    let mut fee_payer: Option<String> = None;
    let mut binary_args: Vec<String> = Vec::new();
    let program_name = args.first().cloned().unwrap_or_else(|| "spel".to_owned());
    let mut remaining_args: Vec<String> = vec![program_name.clone()];
    // Global options after `send`'s or `encode`'s message name, which a field of that name would
    // otherwise lose to them (checked once the message is known).
    let message_at = message_index(&args);
    let mut late_globals: Vec<String> = Vec::new();

    // An option's value, which must be there and not look like another option.
    let required = |value: Option<(usize, &String)>, error: &str| -> String {
        match value {
            Some((_, value)) if !value.starts_with('-') => value.clone(),
            _ => {
                eprintln!("{error}");
                process::exit(1);
            },
        }
    };
    let mut args_iter = args.iter().enumerate().skip(1);
    while let Some((i, arg)) = args_iter.next() {
        if message_at.is_some_and(|m| i > m) {
            if let Some(name) = global_field_name(arg) {
                late_globals.push(name);
            }
        }
        match arg.as_str() {
            "--" => {
                // Everything after `--` is passed through as instruction args
                remaining_args.extend(args_iter.map(|(_, arg)| arg.clone()));
                break;
            },
            "--idl" | "-i" => {
                if let Some((_, value)) = args_iter.next() {
                    idl_path = value.clone();
                }
            },
            "--program" | "-p" => {
                if let Some((_, value)) = args_iter.next() {
                    program_ref = Some(value.clone());
                }
            },
            "--program-id" => {
                eprintln!("⚠️  --program-id is deprecated. Use --program <HEX> instead.");
                if let Some((_, value)) = args_iter.next() {
                    program_ref = Some(value.clone());
                }
            },
            "--type" | "-t" => {
                if let Some((_, value)) = args_iter.next() {
                    type_name = Some(value.clone());
                }
            },
            "--data" | "-d" => {
                if let Some((_, value)) = args_iter.next() {
                    data_hex = Some(value.clone());
                }
            },
            "--format" => {
                inspect_format = Some(required(
                    args_iter.next(),
                    "❌ --format requires a value: text, hex, or json",
                ));
            },
            s if s.starts_with("--format=") => {
                let val = &s["--format=".len()..];
                if val.is_empty() {
                    eprintln!("❌ --format requires a value: text, hex, or json");
                    process::exit(1);
                }
                inspect_format = Some(val.to_string());
            },
            "--fee-payer" => {
                fee_payer = Some(required(
                    args_iter.next(),
                    "❌ --fee-payer requires an account id",
                ));
            },
            "--binary" => {
                binary_args.push(required(
                    args_iter.next(),
                    "❌ --binary requires the program binary's path",
                ));
            },
            _ => remaining_args.push(arg.clone()),
        }
    }

    // An --idl given on the command line wins over spel.toml.
    let idl_explicit = !idl_path.is_empty();

    // The global options as given, for the commands `send` prints to repeat the call.
    let globals: Vec<String> = [
        ("--idl", idl_explicit.then(|| idl_path.clone())),
        ("--program", program_ref.clone()),
        ("--fee-payer", fee_payer.clone()),
    ]
    .into_iter()
    .filter_map(|(flag, value)| value.map(|value| [flag.to_owned(), value]))
    .flatten()
    .chain(
        binary_args
            .iter()
            .flat_map(|binary| ["--binary".to_owned(), binary.clone()]),
    )
    .collect();

    // Load spel.toml config
    let config = env::current_dir()
        .ok()
        .and_then(|cwd| SpelConfig::discover(&cwd));

    // Resolve --program value: config name → program account address.
    //
    // Since LEZ v0.2.5 a program is identified by its deployed header account, which
    // cannot be derived from the binary — so a path is no longer a way to name one.
    // The binary is still resolved alongside, as `spel deploy`'s default.
    let mut program_path: Option<String> = None;
    let mut program_address: Option<String> = None;

    if let Some(ref value) = program_ref {
        let resolved_from_config = config.as_ref().and_then(|(path, cfg)| {
            if cfg.has_program(value) {
                cfg.resolve_program(Some(value))
                    .ok()
                    .map(|prog| (path, prog))
            } else {
                None
            }
        });

        if let Some((config_path, prog)) = resolved_from_config {
            // Config name → address, IDL and binary from the config entry
            let config_dir = config_path.parent().unwrap_or(std::path::Path::new("."));
            if idl_path.is_empty() {
                if let Some(ref idl) = prog.idl {
                    idl_path = config_dir.join(idl).to_string_lossy().to_string();
                }
            }
            program_address = prog.address.clone();
            program_path = prog
                .binary
                .as_ref()
                .map(|b| config_dir.join(b).to_string_lossy().to_string());
        } else if std::path::Path::new(value).exists() {
            eprintln!("❌ --program takes a program account address, not a binary path.");
            eprintln!("   Since LEZ v0.2.5 a program is identified by the header account it was");
            eprintln!("   deployed to, which is chosen at deploy time and is not derivable from");
            eprintln!("   '{}'.", value);
            eprintln!(
                "   Pass --program <address>, or name a [programs.<name>] entry in spel.toml"
            );
            eprintln!("   carrying `address` (and `binary` for privacy-preserving calls).");
            process::exit(1);
        } else {
            program_address = Some(value.clone());
        }
    }

    // Fill gaps from config default program (when --program not given or didn't resolve IDL)
    if let Some((ref config_path, ref cfg)) = config {
        if program_ref.is_none() {
            if let Ok(prog) = cfg.resolve_program(None) {
                let config_dir = config_path.parent().unwrap_or(std::path::Path::new("."));
                if idl_path.is_empty() {
                    if let Some(ref idl) = prog.idl {
                        idl_path = config_dir.join(idl).to_string_lossy().to_string();
                    }
                }
                if program_address.is_none() {
                    program_address = prog.address.clone();
                }
                if program_path.is_none() {
                    program_path = prog
                        .binary
                        .as_ref()
                        .map(|b| config_dir.join(b).to_string_lossy().to_string());
                }
            }
        }
    }

    // An explicit --binary wins over spel.toml's for `deploy`, which takes one program's binary;
    // `send` takes them all.
    let several_binaries = binary_args.len() > 1;
    if let Some(binary) = binary_args.first() {
        program_path = Some(binary.clone());
    }
    let one_binary = |command: &str| {
        if several_binaries {
            eprintln!("❌ {command} takes one --binary");
            process::exit(1);
        }
    };

    // The arguments after the command name.
    let command_args: &[String] = remaining_args.get(2..).unwrap_or_default();

    // Handle commands that don't need an IDL
    if let Some(cmd) = remaining_args.get(1).map(|s| s.as_str()) {
        match cmd {
            "program-id" => {
                inspect_binaries(command_args, inspect_format.as_deref());
                return;
            },
            "program-info" => {
                let json = match inspect_format.as_deref() {
                    None | Some("text") => false,
                    Some("json") => true,
                    Some(other) => {
                        eprintln!("❌ --format: unknown format '{other}'. Expected: text, json");
                        process::exit(1);
                    },
                };
                let mut target: Option<String> = None;
                let mut verify = false;
                let mut verify_binary: Option<String> = None;
                for arg in command_args {
                    match arg.as_str() {
                        "-h" | "--help" => {
                            println!("{}", program_info::USAGE);
                            println!();
                            println!("{}", program_info::HELP);
                            return;
                        },
                        "--verify" => verify = true,
                        s if s.starts_with('-') => {
                            eprintln!("❌ spel program-info: unknown option '{s}'");
                            eprintln!("   {}", program_info::USAGE);
                            process::exit(1);
                        },
                        // The argument after --verify is its binary, unless it names the program
                        // (a spel.toml name or an address, and no such file): `--verify NAME`
                        // verifies NAME against its spel.toml binary.
                        s if verify
                            && verify_binary.is_none()
                            && !(target.is_none()
                                && verify_names_program(s, config.as_ref().map(|(_, c)| c))) =>
                        {
                            verify_binary = Some(s.to_owned())
                        },
                        s if target.is_none() => target = Some(s.to_owned()),
                        s => {
                            eprintln!("❌ spel program-info takes one program, got another: '{s}'");
                            process::exit(1);
                        },
                    }
                }
                // A spel.toml name brings its address and binary; else an address, else the
                // global program.
                let named = target.as_ref().and_then(|name| {
                    config
                        .as_ref()
                        .filter(|(_, cfg)| cfg.has_program(name))
                        .map(|(path, cfg)| (name.clone(), path, cfg))
                });
                let (address, binary) = match (named, target) {
                    (Some((name, path, cfg)), _) => {
                        let prog = cfg.resolve_program(Some(&name)).unwrap_or_else(|e| {
                            eprintln!("❌ {e}");
                            process::exit(1);
                        });
                        let binary = prog.binary.as_ref().map(|b| {
                            let dir = path.parent().unwrap_or(std::path::Path::new("."));
                            dir.join(b).to_string_lossy().to_string()
                        });
                        let address = prog.address.clone().unwrap_or_else(|| {
                            eprintln!(
                                "❌ spel.toml program '{name}' has no `address`: deploy it first"
                            );
                            process::exit(1);
                        });
                        (address, binary_args.first().cloned().or(binary))
                    },
                    (None, Some(address)) => (address, binary_args.first().cloned()),
                    (None, None) => (
                        program_address.clone().unwrap_or_else(|| {
                            eprintln!(
                                "❌ spel program-info needs a program: NAME|ADDRESS, --program,"
                            );
                            eprintln!("   or a spel.toml program with an `address`.");
                            eprintln!("   {}", program_info::USAGE);
                            process::exit(1);
                        }),
                        program_path.clone(),
                    ),
                };
                let address =
                    lee::AccountId::new(hex::decode_bytes_32(&address).unwrap_or_else(|e| {
                        eprintln!("❌ program '{address}': {e}");
                        process::exit(1);
                    }));
                let name = config_programs(config.as_ref())
                    .into_iter()
                    .find(|(_, id)| *id == address)
                    .map(|(name, _)| name);
                // An address with a spel.toml entry verifies against that entry's binary.
                let binary = binary.or_else(|| {
                    let (path, cfg) = config.as_ref()?;
                    // `[programs.NAME]`, or the `[program]` table, whose name is its IDL's.
                    let prog = cfg
                        .resolve_program(Some(name.as_deref()?))
                        .ok()
                        .or(cfg.program.as_ref())?;
                    let binary = prog.binary.as_ref()?;
                    Some(path.parent()?.join(binary).to_string_lossy().to_string())
                });
                let verify = verify.then(|| {
                    verify_binary.or(binary).unwrap_or_else(|| {
                        eprintln!("❌ --verify needs a binary: --verify BINARY, --binary, or the");
                        eprintln!("   program's spel.toml `binary`.");
                        process::exit(1);
                    })
                });
                program_info::program_info_command(
                    address,
                    name,
                    verify.as_deref().map(std::path::Path::new),
                    json,
                )
                .await;
                return;
            },
            "inspect" => {
                let target = remaining_args.get(2).unwrap_or_else(|| {
                    eprintln!("{}", account_inspect::USAGE);
                    process::exit(1);
                });
                // `ACCOUNT@NAME` with a spel.toml program brings that program's IDL.
                let named_idl = send::split_actor(target)
                    .1
                    .filter(|_| !idl_explicit)
                    .and_then(|name| {
                        let (path, cfg) = config.as_ref()?;
                        let idl = cfg.programs.as_ref()?.get(name)?.idl.as_ref()?;
                        Some(path.parent()?.join(idl).to_string_lossy().to_string())
                    });
                let idl_path = named_idl.unwrap_or(idl_path);
                let idl = (!idl_path.is_empty()).then(|| load_idl(&idl_path));
                account_inspect::inspect_command(account_inspect::InspectArgs {
                    target,
                    idl: idl.as_ref(),
                    type_name: type_name.as_deref(),
                    data_hex: data_hex.as_deref(),
                    default_program: program_address.as_deref(),
                    programs: config_programs(config.as_ref()),
                })
                .await;
                return;
            },
            "generate-idl" => {
                let usage_error = |e: String| -> ! {
                    eprintln!("❌ {e}");
                    eprintln!("{}", generate_idl::USAGE);
                    process::exit(1);
                };
                let parsed =
                    generate_idl::parse_args(command_args).unwrap_or_else(|e| usage_error(e));
                // spel.toml fills the gaps when --program names one of its programs, or when no
                // crate directory is given (then its default program). A crate directory alone
                // never picks up another program's settings.
                let from_config = match (&config, &program_ref) {
                    (Some((path, cfg)), Some(name)) => {
                        if !cfg.has_program(name) {
                            usage_error(format!(
                                "--program {name}: generate-idl takes a [programs.<name>] entry \
                                 of spel.toml"
                            ));
                        }
                        cfg.resolve_program(Some(name)).ok().map(|p| (path, p))
                    },
                    (Some((path, cfg)), None) if parsed.crate_dir.is_none() => Some((
                        path,
                        cfg.resolve_program(None)
                            .unwrap_or_else(|e| usage_error(format!("missing <CRATE_DIR>: {e}"))),
                    )),
                    (None, Some(name)) => {
                        usage_error(format!("--program {name}: no spel.toml found to name it"))
                    },
                    _ => None,
                };
                let options = generate_idl::resolve(
                    parsed,
                    from_config.and_then(|(path, p)| Some((path.parent()?, p))),
                )
                .unwrap_or_else(|e| usage_error(e));
                if let Some((path, _)) = from_config {
                    eprintln!(
                        "generate-idl: {} (from {}) · message: {} · state: {} · events: {}",
                        options.crate_dir.display(),
                        path.display(),
                        options
                            .message
                            .as_deref()
                            .unwrap_or("from #[message] marker"),
                        if options.states.is_empty() {
                            "from #[state] markers".to_owned()
                        } else {
                            options.states.join(", ")
                        },
                        options.events.as_deref().unwrap_or("from #[event] markers"),
                    );
                }
                match spel_framework_core::idl_gen::generate_idl(&options, |w| eprintln!("⚠️  {w}"))
                {
                    Ok(idl) => print_idl_json(&idl),
                    Err(e) => {
                        eprintln!("❌ {e}");
                        process::exit(1);
                    },
                }
                return;
            },
            "pda" if private_cmds::is_private_pda(command_args) => {
                let program = program_address.clone().unwrap_or_else(|| {
                    eprintln!("❌ a private PDA needs its program: pass --program");
                    eprintln!("{}", private_cmds::PDA_USAGE);
                    process::exit(1);
                });
                private_cmds::pda_command(command_args, &program, config_programs(config.as_ref()))
                    .await;
                return;
            },
            "blind" => {
                private_cmds::blind_command(command_args);
                return;
            },
            "init" => {
                let rest = command_args;
                if rest.iter().any(|a| a == "-h" || a == "--help") {
                    println!("{}", init::USAGE);
                    println!();
                    println!("Scaffold an actor program: a counter with a core crate (marked for");
                    println!(
                        "generate-idl), a handler crate and a risc0 guest, plus a spel.toml and a"
                    );
                    println!("Makefile (build, idl, deploy, test).");
                    println!();
                    println!(
                        "  --lez-tag / --lez-rev    LEZ version (default: tag {})",
                        init::DEFAULT_LEZ_TAG
                    );
                    println!("  --spel-tag / --spel-rev  spel version for spel-attrs (default: this spel's commit)");
                    println!("  --spel-git <URL>         spel repository (default: logos-co/spel)");
                    println!("  --spel-path <DIR>        a local spel checkout instead of git");
                    return;
                }
                let args = init::parse_args(rest).unwrap_or_else(|e| {
                    eprintln!("❌ {e}");
                    eprintln!("{}", init::USAGE);
                    process::exit(1);
                });
                match init::init_command(&args) {
                    Ok(root) => {
                        eprintln!("✅ Created {}", root.display());
                        eprintln!("   cd {} && make build idl", root.display());
                        eprintln!("   make deploy FEE_PAYER=<funded account>");
                    },
                    Err(e) => {
                        eprintln!("❌ {e}");
                        process::exit(1);
                    },
                }
                return;
            },
            "transfer" => {
                private_cmds::transfer_command(
                    command_args,
                    program_address.as_deref(),
                    config_programs(config.as_ref()),
                )
                .await;
                return;
            },
            "tx" => {
                let json = match inspect_format.as_deref() {
                    None | Some("text") => false,
                    Some("json") => true,
                    Some(other) => {
                        eprintln!("❌ --format: unknown format '{other}'. Expected: text, json");
                        process::exit(1);
                    },
                };
                let mut hash: Option<String> = None;
                let mut wait = false;
                for arg in command_args {
                    match arg.as_str() {
                        "-h" | "--help" => {
                            println!("{}", tx::USAGE);
                            println!();
                            println!("{}", tx::HELP);
                            return;
                        },
                        "--wait" => wait = true,
                        s if s.starts_with('-') && !s.starts_with("0x") => {
                            eprintln!("❌ spel tx: unknown option '{s}'");
                            eprintln!("   {}", tx::USAGE);
                            process::exit(1);
                        },
                        s if hash.is_none() => hash = Some(s.to_owned()),
                        s => {
                            eprintln!("❌ spel tx takes one hash, got another: '{s}'");
                            process::exit(1);
                        },
                    }
                }
                let hash = hash.unwrap_or_else(|| {
                    eprintln!("{}", tx::USAGE);
                    process::exit(1);
                });
                let hash = tx::parse_hash(&hash).unwrap_or_else(|e| {
                    eprintln!("❌ {e}");
                    process::exit(1);
                });
                let idls = tx::Idls {
                    by_program: config_idls(config.as_ref()),
                    explicit: idl_explicit.then(|| load_idl(&idl_path)),
                };
                let programs = config_programs(config.as_ref());
                tx::tx_command(hash, wait, json, &idls, programs).await;
                return;
            },
            "sign" | "submit" => {
                let rest = command_args;
                if rest.iter().any(|a| a == "-h" || a == "--help") {
                    if cmd == "sign" {
                        println!("{}", exchange::SIGN_USAGE);
                        println!();
                        println!("Check an exported transaction's signatures, show what it does (decoded");
                        println!("with the root program's IDL from spel.toml, or --idl), and add what this");
                        println!("wallet can: its signers' next keys, then, once every signer's next key is");
                        println!("in, their signatures. --yes skips the prompt.");
                    } else {
                        println!("{}", exchange::SUBMIT_USAGE);
                        println!();
                        println!("Send an exported transaction once every signer has signed it. Prints the");
                        println!("hash; exits 2 if it was included but reverted.");
                    }
                    return;
                }
                let mut wallet = send::open_wallet(None).unwrap_or_else(|e| {
                    eprintln!("❌ Failed to open the wallet: {e}\n   Set LEE_WALLET_HOME_DIR");
                    process::exit(1);
                });
                if cmd == "submit" {
                    exchange::submit_command(rest, &mut wallet).await;
                    return;
                }
                let programs = config_programs(config.as_ref());
                let idl = sign_idl(
                    rest,
                    config.as_ref(),
                    idl_explicit.then_some(idl_path.as_str()),
                )
                .map(|path| load_idl(&path));
                let names = send::Names {
                    wallet: Some(&wallet),
                    programs,
                };
                exchange::sign_command(rest, &wallet, idl.as_ref(), &names).await;
                return;
            },
            "pda" => {
                // Usage: <bin> --program <address> pda <seed1> [seed2] ...
                if let Some(address) = &program_address {
                    let mut raw_args = vec!["--program-id".to_string(), address.clone()];
                    raw_args.extend_from_slice(command_args);
                    compute_pda_raw(&raw_args);
                    return;
                }
            },
            command @ ("deploy" | "upgrade" | "finalize") => {
                let (usage, help) = match command {
                    "deploy" => (deploy::DEPLOY_USAGE, DEPLOY_HELP),
                    "upgrade" => (deploy::UPGRADE_USAGE, UPGRADE_HELP),
                    _ => (deploy::FINALIZE_USAGE, FINALIZE_HELP),
                };
                let mut immutable = false;
                let mut save = true;
                let mut binary: Option<String> = None;
                for arg in command_args {
                    match arg.as_str() {
                        "--immutable" if command != "finalize" => immutable = true,
                        "--no-save" if command == "deploy" => save = false,
                        "-h" | "--help" => {
                            println!("{usage}");
                            println!();
                            println!("{help}");
                            return;
                        },
                        s if s.starts_with('-') => {
                            eprintln!("❌ spel {command}: unknown option '{s}'");
                            eprintln!("   {usage}");
                            process::exit(1);
                        },
                        s if command == "finalize" => {
                            eprintln!("❌ spel finalize takes no binary: it keeps the deployed code ('{s}')");
                            process::exit(1);
                        },
                        s if binary.is_none() => binary = Some(s.to_string()),
                        s => {
                            eprintln!("❌ spel {command} takes one binary, got another: '{s}'");
                            process::exit(1);
                        },
                    }
                }
                if command == "finalize" {
                    deploy::finalize_command(program_address.as_deref(), fee_payer.as_deref())
                        .await;
                    return;
                }
                if binary.is_none() {
                    one_binary(command);
                }
                let binary = binary.or(program_path.clone()).unwrap_or_else(|| {
                    eprintln!("{usage}");
                    eprintln!("   (no BINARY given and no spel.toml program with a `binary`)");
                    process::exit(1);
                });
                let binary = std::path::Path::new(&binary);
                if command == "deploy" {
                    let address =
                        deploy::deploy_command(binary, fee_payer.as_deref(), immutable).await;
                    record_deployment(
                        config.as_ref(),
                        binary,
                        program_ref.as_deref(),
                        &address.to_string(),
                        save,
                    );
                } else {
                    deploy::upgrade_command(
                        binary,
                        program_address.as_deref(),
                        fee_payer.as_deref(),
                        immutable,
                    )
                    .await;
                }
                return;
            },
            _ => {},
        }
    }

    if idl_path.is_empty() {
        eprintln!("Usage: {program_name} [OPTIONS] <COMMAND> [ARGS]");
        eprintln!();
        eprintln!(
            "Tip: create a spel.toml with [program] or [programs.<name>] to avoid passing flags."
        );
        eprintln!();
        eprintln!("Options:");
        eprintln!(
            "  -i, --idl <FILE>              IDL JSON file (default: the spel.toml program's)"
        );
        eprintln!("  -p, --program <NAME|ADDRESS>  A spel.toml program, or a program's address");
        eprintln!("  --fee-payer <ACCOUNT>         The funded account paying the fees");
        eprintln!(
            "  --binary <FILE>               A program binary (deploy, upgrade, program-info;"
        );
        eprintln!("                                repeatable for send's private calls)");
        eprintln!("  --format <FORMAT>             program-id, program-info and tx output");
        eprintln!("  -t, --type <TYPE>, -d, --data <HEX>  inspect's");
        eprintln!();
        eprintln!("Commands that don't need --idl:");
        eprintln!("  init <PROJECT>           Scaffold an actor program (spel init --help)");
        eprintln!("  deploy [BINARY] --fee-payer <ADDRESS> [--immutable] [--no-save]");
        eprintln!("                           Deploy a program, print its address, record it in spel.toml");
        eprintln!("  upgrade [BINARY] --fee-payer <ADDRESS> [--immutable]");
        eprintln!(
            "                           Upload new code to the --program, keeping its address"
        );
        eprintln!("  finalize --fee-payer <ADDRESS>  Make the --program immutable");
        eprintln!("  program-info [<NAME|ADDRESS>] [--verify [BINARY]] [--format text|json]");
        eprintln!("                           What is deployed, who can upgrade it");
        eprintln!("  tx <HASH> [--wait] [--format text|json]");
        eprintln!(
            "                           Look up a transaction: block, status, decoded message"
        );
        eprintln!(
            "  program-id <FILE> [FILE...]  Extract ProgramId from program .bin (R0BF) binary(ies)"
        );
        eprintln!("  inspect <ACCOUNT>[@<PROGRAM>] [--idl <IDL>] [--type <TYPE>] [--data <HEX>]");
        eprintln!("                           Read and decode an actor's state");
        eprintln!(
            "  generate-idl [<CRATE_DIR>] [--message <ENUM>] [--state <TYPE>]... [--events <MODULE>]"
        );
        eprintln!("               [--namespace <NAME>]");
        eprintln!(
            "                           Missing values come from spel.toml (`core`, [idl-gen])"
        );
        eprintln!();
        eprintln!("  --program <NAME|ADDRESS> pda <SEED> [SEED...]");
        eprintln!("                           Compute a public PDA from raw seeds");
        eprintln!(
            "  {}",
            private_cmds::PDA_USAGE.trim_start_matches("Usage: spel ")
        );
        eprintln!("                           A private PDA; --register records it in the wallet");
        eprintln!(
            "  {}",
            private_cmds::BLIND_USAGE.trim_start_matches("Usage: spel ")
        );
        eprintln!(
            "  {}",
            private_cmds::TRANSFER_USAGE.trim_start_matches("Usage: spel ")
        );
        eprintln!("  sign <FILE> [--yes]      Sign an exported transaction (send --export)");
        eprintln!(
            "  submit <FILE>            Send an exported transaction once every signer signed"
        );
        eprintln!();
        eprintln!("Commands that need an IDL (--idl, or a spel.toml program):");
        eprintln!(
            "  send --root <ACCOUNT>[@<PROGRAM>] [SEND OPTIONS] [--] <MESSAGE> [--field value]..."
        );
        eprintln!("                           Send a message to an actor");
        eprintln!("  encode <MESSAGE> [--field value]...  Print a message's Borsh encoding as hex");
        eprintln!("  idl                      Print the IDL");
        eprintln!("  --help                   send's options and the IDL's messages");
        process::exit(1);
    }

    let idl = load_idl(&idl_path);

    let subcmd = remaining_args.get(1).map(|s| s.as_str());
    let binary_name = std::path::Path::new(&program_name)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| program_name.clone());

    match subcmd {
        Some("--help") | Some("-h") | None => {
            print_help(&idl, &binary_name);
        },
        Some("idl") => print_idl_json(&idl),
        Some("program-id") => {
            inspect_binaries(command_args, inspect_format.as_deref());
        },
        Some("send") => {
            if let Some(message) = send::parse_send_args(command_args)
                .ok()
                .and_then(|flags| idl.message(&flags.message).cloned())
            {
                refuse_late_globals(&late_globals, &message);
            }
            let programs = config_programs(config.as_ref());
            send::send_command(
                command_args,
                &idl,
                program_address.as_deref(),
                fee_payer.as_deref(),
                programs,
                binary_args,
                config_binaries(config.as_ref()),
                globals,
            )
            .await;
        },
        Some("encode") => {
            let name = remaining_args.get(2).unwrap_or_else(|| {
                eprintln!("Usage: {program_name} encode <MESSAGE> [--field value ...]");
                process::exit(1);
            });
            let message = idl.message(name).unwrap_or_else(|| {
                eprintln!("❌ No message '{}' in the IDL", name);
                print_help(&idl, &binary_name);
                process::exit(1);
            });
            refuse_late_globals(&late_globals, message);
            let values = parse_message_args(remaining_args.get(3..).unwrap_or_default(), message);
            match encode_message(&idl, message, &values) {
                Ok(bytes) => println!("{}", hex::hex_encode(&bytes)),
                Err(e) => {
                    eprintln!("❌ {e}");
                    process::exit(1);
                },
            }
        },
        Some("pda") => {
            eprintln!("❌ spel pda derives from raw seeds and needs the program's address:");
            eprintln!("   spel --program <address> pda <seed1> [seed2] ...");
            process::exit(1);
        },
        Some(cmd) => match idl.message(cmd) {
            Some(message) => {
                parse_message_args(command_args, message);
                eprintln!("❌ Messages are sent with `spel send`:");
                eprintln!("   {}", send::USAGE);
                process::exit(1);
            },
            None => {
                eprintln!("Unknown command: {}", cmd);
                print_help(&idl, &binary_name);
                process::exit(1);
            },
        },
    }
}

/// Record a deploy's address in the spel.toml entry whose `binary` was deployed, unless `save`
/// is off or no entry has it; otherwise say how to address the program.
fn record_deployment(
    config: Option<&(std::path::PathBuf, SpelConfig)>,
    binary: &std::path::Path,
    selected: Option<&str>,
    address: &str,
    save: bool,
) {
    let hint = || {
        eprintln!("   Address it with --program {address}, or set `address = \"{address}\"` in");
        eprintln!("   its spel.toml entry.");
    };
    let Some((path, cfg)) = config.filter(|_| save) else {
        hint();
        return;
    };
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let entry = match cfg.entry_for_binary(dir, binary, selected) {
        Ok(Some(entry)) => entry,
        Ok(None) => {
            eprintln!("   No spel.toml entry has this binary, so none records the address.");
            hint();
            return;
        },
        Err(e) => {
            eprintln!("⚠️  Not recorded in spel.toml: {e}.");
            hint();
            return;
        },
    };
    match config::record_address(path, &entry, address) {
        Ok(Some(previous)) if previous != address => eprintln!(
            "   Recorded in {} {entry}: address {previous} → {address}.",
            path.display()
        ),
        Ok(_) => eprintln!("   Recorded in {} {entry}.", path.display()),
        Err(e) => {
            eprintln!("⚠️  Couldn't record the address in spel.toml: {e}.");
            hint();
        },
    }
}

/// Whether `arg`, after `program-info --verify`, names the program rather than the binary: a
/// spel.toml program name or an address, and not an existing file.
fn verify_names_program(arg: &str, config: Option<&SpelConfig>) -> bool {
    !std::path::Path::new(arg).exists()
        && (config.is_some_and(|cfg| cfg.has_program(arg)) || hex::decode_bytes_32(arg).is_ok())
}

/// spel.toml's programs with an address, by name, for `NAME` in `ACCOUNT@NAME` and for naming a
/// program in output. A `[program]` table has no name of its own: it takes its IDL's `name`
/// (what the IDL check compares), and is left out when it has no readable IDL.
fn config_programs(
    config: Option<&(std::path::PathBuf, SpelConfig)>,
) -> Vec<(String, lee::AccountId)> {
    let Some((path, cfg)) = config else {
        return Vec::new();
    };
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let single = cfg
        .program
        .iter()
        .filter_map(|program| Some((single_program_name(dir, program)?, program)));
    cfg.programs
        .iter()
        .flatten()
        .map(|(name, program)| (name.clone(), program))
        .chain(single)
        .filter_map(|(name, program)| {
            let address = program.address.as_deref()?;
            match hex::decode_bytes_32(address) {
                Ok(bytes) => Some((name, lee::AccountId::new(bytes))),
                Err(e) => {
                    eprintln!("⚠️  spel.toml program {name} address '{address}': {e}");
                    None
                },
            }
        })
        .collect()
}

/// A `[program]` table's name: its IDL's `name`.
fn single_program_name(dir: &std::path::Path, program: &config::ProgramConfig) -> Option<String> {
    let json = fs::read_to_string(dir.join(program.idl.as_ref()?)).ok()?;
    SpelIdl::from_json(&json).ok().map(|idl| idl.name)
}

/// The IDL `spel sign` decodes a file's message with: the spel.toml program's whose address is
/// the root's program, else an explicit `--idl`.
fn sign_idl(
    args: &[String],
    config: Option<&(std::path::PathBuf, SpelConfig)>,
    explicit: Option<&str>,
) -> Option<String> {
    let root_program = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .and_then(|path| exchange::TxFile::load(path).ok())
        .and_then(|file| file.message().ok())
        .map(|message| message.execution.root.to.program_account_id);
    let from_config = config.and_then(|config| config_idl_path(config, root_program?));
    from_config.or_else(|| explicit.map(str::to_owned))
}

/// The IDL path of the spel.toml program at `program`: a `[programs.<name>]` entry, or the
/// `[program]` table.
fn config_idl_path(
    (path, cfg): &(std::path::PathBuf, SpelConfig),
    program: lee::AccountId,
) -> Option<String> {
    let entry = cfg
        .programs
        .iter()
        .flatten()
        .map(|(_, entry)| entry)
        .chain(cfg.program.iter())
        .find(|entry| {
            entry
                .address
                .as_deref()
                .and_then(|address| hex::decode_bytes_32(address).ok())
                .is_some_and(|bytes| lee::AccountId::new(bytes) == program)
        })?;
    Some(
        path.parent()?
            .join(entry.idl.as_ref()?)
            .to_string_lossy()
            .to_string(),
    )
}

/// The global options that take a value, short forms included.
const GLOBAL_VALUE_FLAGS: &[&str] = &[
    "--idl",
    "-i",
    "--program",
    "-p",
    "--program-id",
    "--type",
    "-t",
    "--data",
    "-d",
    "--format",
    "--fee-payer",
    "--binary",
];

/// Where `send`'s or `encode`'s message name is in the command line `args`, when it comes before
/// any `--` (after one, nothing is a global option anyway).
fn message_index(args: &[String]) -> Option<usize> {
    let mut command: Option<&str> = None;
    let mut send_value = false;
    let mut i = 1;
    while let Some(arg) = args.get(i).map(String::as_str) {
        if arg == "--" {
            return None;
        }
        if GLOBAL_VALUE_FLAGS.contains(&arg) {
            i += 2;
            continue;
        }
        match command {
            None if !arg.starts_with('-') => command = Some(arg),
            None => {},
            Some("send") if send_value => send_value = false,
            Some("send") if send::VALUE_FLAGS.contains(&arg) => send_value = true,
            Some("send" | "encode") if !arg.starts_with('-') => return Some(i),
            Some("send" | "encode") => {},
            Some(_) => return None,
        }
        i += 1;
    }
    None
}

/// The field name a long global option would be as a message field (`--fee-payer` →
/// `fee-payer`), or `None` for anything else.
fn global_field_name(arg: &str) -> Option<String> {
    if arg.starts_with("--format=") {
        return Some("format".to_owned());
    }
    (arg.starts_with("--") && GLOBAL_VALUE_FLAGS.contains(&arg)).then(|| arg[2..].to_owned())
}

/// Stop when a global option after the message name has the name of one of its fields: spel
/// took it as the global option, so the field would be missing or the call would change.
fn refuse_late_globals(late: &[String], message: &spel_framework_core::idl::IdlMessage) {
    for name in late {
        if message
            .fields
            .iter()
            .any(|field| cli::field_flag(&field.name) == *name)
        {
            eprintln!(
                "❌ --{name} after the message is spel's global option, but {} has a --{name} \
                 field.",
                message.name
            );
            eprintln!("   Put `--` before the message name; everything after it is the message's.");
            process::exit(1);
        }
    }
}

/// Every spel.toml program's IDL, by its address, for decoding calls to it. An IDL that can't be
/// read is left out, with a warning.
fn config_idls(
    config: Option<&(std::path::PathBuf, SpelConfig)>,
) -> Vec<(lee::AccountId, SpelIdl)> {
    let Some((path, cfg)) = config else {
        return Vec::new();
    };
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let named = cfg
        .programs
        .iter()
        .flatten()
        .map(|(name, program)| (format!("[programs.{name}]"), program));
    let single = cfg
        .program
        .iter()
        .map(|program| ("[program]".to_owned(), program));
    named
        .chain(single)
        .filter_map(|(name, program)| {
            let address = hex::decode_bytes_32(program.address.as_deref()?).ok()?;
            let idl_path = dir.join(program.idl.as_ref()?);
            let idl = fs::read_to_string(&idl_path)
                .map_err(|e| e.to_string())
                .and_then(|json| SpelIdl::from_json(&json));
            match idl {
                Ok(idl) => Some((lee::AccountId::new(address), idl)),
                Err(e) => {
                    eprintln!("⚠️  spel.toml {name} IDL {}: {e}", idl_path.display());
                    None
                },
            }
        })
        .collect()
}

/// Every spel.toml program's `binary`, resolved against the file's directory.
fn config_binaries(config: Option<&(std::path::PathBuf, SpelConfig)>) -> Vec<String> {
    let Some((path, cfg)) = config else {
        return Vec::new();
    };
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    cfg.programs
        .iter()
        .flat_map(|programs| programs.values())
        .chain(cfg.program.iter())
        .filter_map(|program| program.binary.as_ref())
        .map(|binary| dir.join(binary).to_string_lossy().to_string())
        .collect()
}

/// Read and parse an IDL file, exiting with a message on failure.
fn load_idl(path: &str) -> SpelIdl {
    let content = fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("Error reading IDL '{}': {}", path, e);
        process::exit(1);
    });
    SpelIdl::from_json(&content).unwrap_or_else(|e| {
        eprintln!("❌ {e}");
        process::exit(1);
    })
}

/// Compute an arbitrary PDA from a program ID and raw seeds — no IDL required.
///
/// `args` is `--program-id <address> <seed1> [seed2] ...`, built from `spel --program <P> pda`.
///
/// Seeds are read as [`private_cmds::seed_bytes`] reads them:
///   - `account:<label | id>` (the account's id)
///   - hex string (64 chars = 32 bytes, optionally `0x`)
///   - plain string (at most 32 bytes, zero-padded)
///
/// One seed is the PDA seed itself, several are combined as SHA-256(seed1 || seed2 || ...)
/// ([`private_cmds::combine_seeds`]). Output: the base58 `AccountId::for_public_pda`.
///
/// Print an IDL as pretty JSON, or exit 1 if it can't be serialized.
fn print_idl_json(idl: &SpelIdl) {
    match idl.to_json_pretty() {
        Ok(json) => println!("{json}"),
        Err(e) => {
            eprintln!("❌ serializing the IDL: {e}");
            process::exit(1);
        },
    }
}

/// Example:
///   spel --program multisig pda multisig_vault__ <create_key_hex>
fn compute_pda_raw(args: &[String]) {
    use lee::AccountId;
    use lee_core::program::PdaSeed;

    // Parse --program-id (the program's deployed account, since LEZ v0.2.5)
    let pid_hex = match args.windows(2).find_map(|pair| match pair {
        [flag, value] if flag == "--program-id" => Some(value),
        _ => None,
    }) {
        Some(value) => value,
        None => {
            eprintln!("Usage: pda --program-id <address> <seed1> [seed2] ...");
            process::exit(1);
        },
    };

    let pid_bytes = spel_framework_core::pda::parse_bytes32(pid_hex).unwrap_or_else(|e| {
        eprintln!("❌ Invalid program address '{}': {}", pid_hex, e);
        process::exit(1);
    });
    let program_account_id = AccountId::new(pid_bytes);

    // Collect seed args (everything that's not --program-id or its value)
    let mut raw_seeds: Vec<&str> = Vec::new();
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--program-id" {
            skip_next = true;
            continue;
        }
        if arg.starts_with("--") {
            continue;
        }
        raw_seeds.push(arg);
    }
    if raw_seeds.is_empty() {
        eprintln!("❌ At least one seed required");
        eprintln!("Usage: pda --program-id <address> <seed1> [seed2] ...");
        process::exit(1);
    }

    // The seed formats of a private PDA and of `transfer --to pda:`, so all three agree on an
    // address. Only an `account:` seed with a label needs the wallet.
    let wallet = raw_seeds
        .iter()
        .any(|raw| raw.starts_with("account:"))
        .then(|| send::open_wallet(None).ok())
        .flatten();
    let names = send::Names {
        wallet: wallet.as_ref(),
        programs: Vec::new(),
    };
    let seeds = raw_seeds
        .iter()
        .map(|raw| private_cmds::seed_bytes(raw, &names))
        .collect::<Result<Vec<_>, String>>()
        .unwrap_or_else(|e| {
            eprintln!("❌ {e}");
            process::exit(1);
        });
    let combined = *private_cmds::combine_seeds(&seeds).as_bytes();

    let pda_seed = PdaSeed::new(combined);
    let account_id = AccountId::for_public_pda(&program_account_id, &pda_seed);
    println!("{}", account_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(line: &str) -> Option<usize> {
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        message_index(&args)
    }

    #[test]
    fn the_message_name_comes_after_sends_flags_and_their_values() {
        assert_eq!(
            index("spel send --root a --signer b increment --by 2"),
            Some(6)
        );
        assert_eq!(
            index("spel --program token send --root a --dry-run increment"),
            Some(7)
        );
        // A global option's value is not the command or the message.
        assert_eq!(index("spel send --fee-payer p --root a increment"), Some(6));
        assert_eq!(index("spel --idl x.json encode transfer --to t"), Some(4));
    }

    #[test]
    fn there_is_none_after_a_separator_or_for_other_commands() {
        assert_eq!(index("spel send --root a -- increment --data 1"), None);
        assert_eq!(index("spel inspect alice --data 00"), None);
        assert_eq!(index("spel send --root a"), None);
    }

    #[test]
    fn after_verify_a_program_name_or_address_is_the_program() {
        let config: SpelConfig = toml::from_str("[programs.counter]\nidl = \"c.json\"").unwrap();
        assert!(verify_names_program("counter", Some(&config)));
        assert!(verify_names_program(&"ab".repeat(32), None));
        // Anything else is the binary to verify against.
        assert!(!verify_names_program("counter.bin", Some(&config)));
        assert!(!verify_names_program("counter", None));
        // An existing file is the binary, even when its name is a program's.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("counter");
        fs::write(&file, b"").unwrap();
        assert!(!verify_names_program(file.to_str().unwrap(), Some(&config)));
    }

    #[test]
    fn a_single_program_table_is_named_by_its_idl() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("counter.json"),
            r#"{"version": "2", "name": "counter", "messages": [], "types": []}"#,
        )
        .unwrap();
        let address = "ab".repeat(32);
        let path = dir.path().join("spel.toml");
        let config: SpelConfig = toml::from_str(&format!(
            "[program]\naddress = \"{address}\"\nidl = \"counter.json\""
        ))
        .unwrap();
        let programs = config_programs(Some(&(path.clone(), config)));
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].0, "counter");
        assert_eq!(
            programs[0].1.to_string(),
            lee::AccountId::new([0xab; 32]).to_string()
        );
        // Without a readable IDL it has no name, so it isn't listed.
        let config: SpelConfig =
            toml::from_str(&format!("[program]\naddress = \"{address}\"")).unwrap();
        assert!(config_programs(Some(&(path, config))).is_empty());
    }

    #[test]
    fn a_programs_idl_is_found_by_its_address_in_either_table() {
        let path = std::path::PathBuf::from("/p/spel.toml");
        let address = "ab".repeat(32);
        let program = lee::AccountId::new([0xab; 32]);
        for table in ["[program]", "[programs.counter]"] {
            let config: SpelConfig = toml::from_str(&format!(
                "{table}\naddress = \"{address}\"\nidl = \"counter.json\""
            ))
            .unwrap();
            let config = (path.clone(), config);
            assert_eq!(
                config_idl_path(&config, program).as_deref(),
                Some("/p/counter.json"),
                "{table}"
            );
            assert_eq!(config_idl_path(&config, lee::AccountId::new([1; 32])), None);
        }
    }

    #[test]
    fn long_global_options_name_a_field() {
        assert_eq!(
            global_field_name("--fee-payer").as_deref(),
            Some("fee-payer")
        );
        assert_eq!(
            global_field_name("--format=json").as_deref(),
            Some("format")
        );
        assert_eq!(global_field_name("-p"), None);
        assert_eq!(global_field_name("--root"), None);
    }
}
