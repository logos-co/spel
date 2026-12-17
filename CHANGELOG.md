## Unreleased

### 💥 Breaking Changes

- **`spel-framework-core`'s IDL generator API.** `IdlGenError` has a new variant, `SameName`.
  `source::crate_items` also returns each `mod` item, without its content, and reads the library
  at `[lib] path` when the manifest sets one.

### 🐛 Fixes

- **`spel generate-idl` follows imports into any dependency.** A referenced type that isn't in
  the crate or its path dependencies is found through the crate's `use` declarations and `pub use`
  re-exports, in git, registry and `workspace = true` dependencies too, and read with the features
  cargo enables for it. This takes one `cargo metadata --offline --locked` run, so the
  dependencies must be fetched and `Cargo.lock` current. Two different types that reach the IDL
  under one name, one of them through an import, now fail generation instead of one silently
  replacing the other. Within the crate and its path dependencies a name still means its first
  definition. A path whose imports take too many steps to follow fails with a warning that names
  it.
- **`spel generate-idl` reads modules the way rustc does**: `#[path]` relative to the declaring
  file, `#[path]` on an inline module, the child modules of a `#[path]` file beside it, and a
  crate's `[lib] path` root.

## v0.8.1 (2026-12-04)

### 💥 Breaking Changes

- **LEZ v0.4.1.** Its public signatures are bound to the chain's zone (`getZoneId`), so a spel
  linking v0.4.0-rc6 can't send to a v0.4.1 chain. All LEZ crates, and the tag `spel init`
  writes, move to `v0.4.1`.
- **`send --export` files are version 4**, with a `zone` field: the exporter's chain's zone, which
  every signature covers. `sign` and `submit` refuse a file for another zone. Version 3 files
  (rc6) are refused by their version; export again.

### 🐛 Fixes

- **`spel deploy` and `spel upgrade` check LEZ v0.4.1's loader caps first**: at most 8
  `PT_LOAD` segments and 4 MiB of loadable memory. `program_loader` only finds out when it creates
  or rewrites the header, after every segment is written and paid for. Now a program over either
  cap is refused before anything is sent.

## v0.8.0 (2026-11-30)

### 💥 Breaking Changes

- **LEZ v0.4.0-rc6 and its actor model.** A program handles one message for one actor and is
  written against `lee_core` directly. The guest framework (`spel-framework`,
  `spel-framework-macros`, `#[lez_program]`) and instruction transactions are retired;
  `spel-client-gen` is parked outside the workspace. Authority is per actor: a program checks
  `input.is_authorized()`, which the scaffold and the payroll fixture use. A public account's
  key rotates with every nonce.
- **r0vm 3.1.** LEZ v0.4.0-rc6 links risc0-zkvm 3.1, so proving a private call (`send`,
  `transfer`), and the LEZ sequencer, need the r0vm 3.1 server (`rzup install`); an older one is
  refused.
- **IDL version 2**, generated from a program's core crate: `messages` (the variant index is the
  Borsh tag), `state_types`, `events` and `types`, no accounts. `spel generate-idl [<CRATE_DIR>]`
  takes `--message`, `--state` (repeatable), `--events` and `--namespace`, else the program's
  `core` and `[idl-gen]` in `spel.toml`, else the crate's `#[message]` / `#[state]` / `#[event]`
  markers (the new `spel-attrs` crate). Version 1 IDLs, and early v2 ones with a `state` field,
  are refused with a hint to regenerate.
- **`spel send --root ACCOUNT[@PROGRAM]`** replaces instruction calls: explicit `--signer`s, an
  access list from the root, `--actor`s and account fields (`--no-auto-actors`), a guardrail
  printed before sending, and what changed printed after. Exit `0` changed, `2` nothing changed
  (refused in simulation and not sent, reverted, or a no-op), `1` error. **`spel inspect
  ACCOUNT[@PROGRAM]`** reads and decodes an actor's state, or lists an account's states.
  **`spel encode`** prints a message's Borsh bytes.

### ✨ Features

- **`--signer ACCOUNT@PROGRAM`** authorizes one actor of an account; `--signer ACCOUNT` still
  authorizes all its declared actors. On LEZ v0.4.0 a signature authorizes only the actors it
  marks, so an actor reached in simulation joins unauthorized, on a signer's account too
  (it used to stop the send with exit `2`), a fee payer signs for the fee alone (`send` used to
  refuse a payer with an unsigned actor in the call), and the commands `send` prints declare
  each authorized actor as `--signer ACCOUNT@PROGRAM`.
- **A public `--fee-payer` for a private call** declares the fee outside the proof. Its
  signature is the one that authorizes its actor in the call, so it must be a `--signer` there;
  `send` refuses it otherwise. That authority isn't scoped to the fee: the call's programs can
  act for the actor (for `PAYER@native`, spend the payer's balance).
- **The fee a transaction was charged**, from its block's receipt: `send`, `submit` and
  `transfer` print it once the transaction lands (`Fee charged: …`), and `spel tx` shows it
  (`charged`: base fee, tip, execution and storage gas, refund).

- **`spel upgrade`** uploads new code for a deployed program and keeps its address and state
  (LEZ's `UpdateHeader`); `--immutable` locks it. **`spel finalize`** makes a program immutable
  without changing its code. Both check, before anything is paid, that the program is mutable
  and that this wallet holds its header's key, and `upgrade` refuses the code already deployed.
- **`spel tx HASH`** looks a transaction up: its block, whether it applied or reverted (exit
  `0`/`2`), and its call decoded through the called program's IDL, with actors, signers and fee;
  for a privacy-preserving one, what its proof makes public. `--wait` waits for inclusion;
  `--format json` for scripts.
- **`spel deploy` records the address in `spel.toml`**, in the entry whose `binary` it deployed
  (`--program` picks one when several share it), keeping comments and layout; `--no-save` skips
  it. `make deploy` in a scaffold now just runs `spel deploy`: its `sed` rewrote the first
  `address` line of the file, the wrong entry in a multi-program `spel.toml`.
- **`spel program-info`** shows what is deployed at a program's address: ImageID, segments,
  whether it is immutable and whether this wallet can upgrade it. `--verify` compares a local
  build's ImageID and exits `2` on a mismatch; `--format json` for scripts.
- **Private calls.** `spel send` sends a privacy-preserving transaction when an actor's account
  is private (`Private/<id>`, a private label, or an id the wallet witnesses privately), or when
  it has a `--seal DEST` / `--recover DEST` credit. The programs it runs, the root's and every
  one the simulation reaches, are loaded from the chain, or from a local binary (the new
  repeatable global `--binary`, or any `spel.toml` `binary`) whose ImageID matches the deployed
  code. Only `--signer` authorizes, as in public
  calls: a private signer with the wallet's authorization key (a private PDA can't be one).
  Actors the call reaches by sync messages are inferred from the wallet's
  simulation and added without authority; one on a signer's account stops
  the send with the command that declares it. A revert after inclusion
  exits `2`, and private states are reported before and after from the wallet's decrypted copy.
- **`--seal` / `--recover`:** a credit to a private recipient (a wallet account, or `keys:FILE`
  from `wallet account show-keys`), sealed from private execution or with a recovery binding
  from public execution. A public recipient is refused: it's declared with `--actor
  ACCOUNT@PROGRAM`, so the credit reaches the right actor.
- **`spel transfer --to pda:SEED`** funds a public PDA of `--program`. A fresh public account
  is credited only with evidence that someone controls it; `pda:` names the PDA by program and
  seed, which is that evidence. By its bare id, a PDA's first deposit was refused ("declared
  public but not admitted").
- **A public `spel pda` takes the private PDA's seed formats** (`account:<ACCOUNT>`, `0x` hex):
  it read `account:boss` as the string "account:boss", so it disagreed with the private PDA and
  with `transfer --to pda:` on the same seed.
- **A `--recover` to a recipient already bound on chain** adds nothing private: the wallet
  reuses the binding. `send` looks the bindings up before planning, so a call with nothing else
  private is planned, shown (guardrail and dry run, `recover_bound`) and paid as the public
  transaction the wallet sends: a public `--fee-payer` pays, a private one is refused. It used to
  plan a private call, ignore the private payer, and charge the first signer.
- **`--fee-payer`** is checked before sending: the wallet must hold its key, and a public call's
  payer must be public. A private call with no
  payer the wallet can find fails with a hint to pass `--signer` or `--fee-payer`.
- **`keys:FILE` in account fields:** `send … -- pay --employee keys:emp1.keys` fills in the id
  derived from the keys (also in `Vec<account_id>` elements). The credit still needs `--seal`.
- **A missing seal** is named: when private execution sends an async message nothing seals,
  `send` prints the destination and the command with the `--seal` added.
- **`native`** names the native token program: `ACCOUNT@native` is an account's balance, which
  `inspect` prints as `{"balance": …}`.
- **`spel inspect`** reads private accounts, syncing the wallet first.
- **`spel pda … --owner ACCOUNT | --group GROUP [--register [--label L] [--rescan]]`** derives a
  private PDA under an owned account's keys or a wallet group's secret, and records it in the
  wallet so calls can witness it. Seeds may be `account:<ACCOUNT>`, 64 hex digits (with or
  without `0x`), or a string of up to 32 bytes. A
  group's PDA derives from the program's ImageID, read from its deployed header.
- **`spel blind BASE FACTOR [--hex]`:** `AccountId::blinded`, for derived seeds and pseudonyms.
- **`spel transfer --from A --to B --amount N`:** native balance between any accounts the wallet
  can act for, including group-shared private PDAs, or to `keys:FILE`.

- **Signing in several wallets** is back, for v0.4 public transactions. Each signature covers
  every signer's next key (LEZ rotates a public account's key with every nonce), so it takes two
  rounds. `send --co-signer ACCOUNT --export FILE` writes the transaction with its fee measured
  (simulated with every signer authorized) and this wallet's signers' next keys, signed if it
  holds every signer; `spel sign FILE [--yes]` checks the signatures against the signers' keys on
  chain, shows what the message does (decoded with the root program's IDL), and adds this
  wallet's next keys, then its signatures once every next key is in; it refuses a stale file. `spel
  submit FILE` sends it once every signer signed. The file format is version 3 (JSON over the
  Borsh `public_transaction::Message`, with a next key and signature per signer).
- **`spel init <PROJECT>`** is back, for actor programs: it scaffolds a counter with a core
  crate, a handler crate with host tests, a risc0 guest (`lee_core::actor_entrypoint!`), a
  `spel.toml` and a Makefile (`build`, `idl`, `deploy`, `test`). It pins LEZ `v0.4.0-rc6`
  (`--lez-tag`/`--lez-rev`) and spel-attrs at the commit spel was built from
  (`--spel-tag`/`--spel-rev`/`--spel-path`, `--spel-git`). The guest uses risc0-zkvm 3.1 (every
  3.0 release is yanked) and resolves dependencies for its rustc 1.88.
- **`generate-idl` reads markers behind a feature:** `#[cfg_attr(feature = "idl",
  spel_attrs::message)]` counts, so `spel-attrs` can be an optional dependency.

### 🐛 Fixes

- `generate-idl` describes `PdaSeed` (as `[u8; 32]`) instead of failing on it.
- `Vec<account_id>` message fields take comma-separated ids instead of failing to encode.
- `u16` message fields, and `Vec`s of `u16` or signed integers, couldn't be encoded (a "type
  mismatch"); they now are. A bad element in a `Vec<u8>` or `Vec<u32>` value is an error naming
  it: in a `Vec<u32>` it used to be skipped, encoding a shorter list than was given.
- `spel deploy` reads the program header back before reporting success. It waited only for its
  transactions' inclusion, so a header transaction that landed reverted still printed the
  address and wrote it to spel.toml, an address with no program behind it.
- `spel program-id` exits `1` when a file can't be read or isn't a program binary (it exited
  `0`). `spel program-info --verify NAME` verifies NAME instead of reading it as the binary.
  A `[program]` spel.toml table is named by its IDL's `name` (it had no name, so `tx` showed a
  raw id and the `--idl` check skipped it). `spel deploy` also drops a `# address = …`
  placeholder on its table's last line. Decoding an enum with no variants is an error, not a
  panic.
- Without `--`, a message field named like a global option (`--data`, `--program`, `--idl`, …)
  after the message name was taken as that option: the field went missing, or, for `--program`,
  the call silently changed program. `send` and `encode` now stop and ask for the `--`.
- A public `send` whose transaction reverted in its block (it passed simulation, but the state
  it ran on changed) reported the fee payer's balance as a change, or a no-op, with exit `0`; it
  now says it reverted and exits `2`.
- A transaction that landed is reported even when the wallet's private sync after it fails:
  `send`, `transfer` and `submit` exited `1` without printing the hash. They now print it, and
  `send` and `transfer` warn to run `wallet account sync-private`; `submit` no longer syncs.
- A message field given twice, other than a `Vec<string>`, kept only the last value: a list
  flag repeated (`--members A --members B`) sent a one-element list. It is now an error, and
  for a list it points to the comma-separated form. A hex value with a non-ASCII character is
  an error instead of a panic. `spel sign` finds the IDL of a program in a `[program]` table,
  not only in `[programs.*]`. `make idl` in a scaffolded project writes to a temporary file
  first, so a failed generation no longer leaves an empty IDL behind.
- `spel deploy` counts program_loader segments over a packaged binary's user ELF, as the loader
  does, instead of the whole `.bin`, which could ask for one segment too many and fail.

## v0.7.0 (2026-09-16)

### 💥 Breaking Changes

- **Upgrade to LEZ v0.2.4.** The Logos Execution Zone dependency moves from `v0.2.0` to
  `v0.2.4` across every crate. Tooling that writes the LEZ wallet config must use the
  `sequencers: [{ sequencer_addr }]` array — the old flat `sequencer_addr` key is silently
  ignored. (#256, #260)
- **Private PDAs need a viewing key.** Since LEZ v0.2.1 a private PDA is derived from
  `SHA256(prefix || program_id || seed || npk || vpk || identifier)`, so
  `#[account(private_pda, …)]` now requires `vpk = arg("…")` alongside `npk` — existing
  programs fail to compile until it is added. `spel pda` likewise needs `--vpk` (and accepts
  `--identifier`, below). (#256)
- **`compute_private_pda` signature.** `(program_id, seeds, npk)` becomes
  `(program_id, seeds, npk, vpk, identifier)`. Pass `DEFAULT_PRIVATE_PDA_IDENTIFIER` for the
  previous behaviour. (#256, #274)
- **`#[account(signer)]` now claims the signer while it is still unowned.** It emits the new
  `AutoClaim::ClaimedIfDefault(Claim::Authorized)`. Without it, an unowned signer was rejected
  by LEZ on its second transaction. (#262)

  > ⚠️ **Initialise wallet accounts before using them with SPEL programs.**
  > `wallet account new public` does not do this. If a never-initialised account signs for a
  > SPEL program first, that program becomes the account's permanent owner, and the account
  > can then **receive but never send** native tokens (`UnauthorizedBalanceDecrease`).
  > Run `wallet auth-transfer init --account-id <id>` first; accounts owned by the transfer
  > program are unaffected. Verified on a local LEZ v0.2.4 chain. LEZ's own
  > `hello_world_with_authorization` example claims signers the same way.

- **`spel` library API.** `parse::parse_value` takes a third argument,
  `types: &[IdlTypeDef]` — pass `&[]` for primitive types (#257).
  `generate_idl_from_file_with_deps` and `collect_items_from_crate_dirs` take a warning
  callback — a no-op closure keeps the previous behaviour (#253).

### ✨ Features

- **Extension libraries.** A program can activate an extension crate with a marker attribute
  under `#[lez_program]`. The extension can contribute instructions to the consumer's
  dispatcher, inject accounts into instructions it gates, and wrap every instruction. These
  flow into the IDL, generated FFI and generated UI like native ones. See
  `docs/extension-trust-model.md`. (#257)
- **Standalone `#[instruction]` strips `#[account(…)]` attributes**, so extension libraries
  can `pub use spel_framework::instruction;` instead of shipping their own proc-macro. (#276)
- **Witness exchange for multi-signature transactions** — `--export` and `--co-signer` build
  a partially signed transaction; `spel sign` and `spel submit` complete and broadcast it.
  (#246)
- **`Vec<u64>`, `Vec<u128>` and `Vec<bool>` instruction arguments** from comma-separated
  lists. An empty string is an empty list; an empty or malformed element is an error naming
  its index. (#266)
- **`spel pda --identifier <u128>`** for private PDAs derived with a non-zero identifier.
  (#274)
- **`spel init --spel-git <URL>`** scaffolds against a fork's framework. (#255)

### 🐛 Fixes

- **`spel init` projects build their FFI again.** The scaffold pinned the FFI crate's
  `spel-framework-core` to `v0.4.0` while the guest and `examples/` followed `main`, so
  since v0.5.0 `make ffi` — and `make all` / `ui-build` / `install` — failed on a fresh
  project with `cannot find function compute_pda_raw`. Every crate `init` writes now uses
  one default, and a test holds them together. Existing projects: change the FFI crate's
  `spel-framework-core` to match `methods/guest`. `spel init --help` also shows the real
  defaults. (#280)
- **`spel program-id` explains a raw ELF** instead of failing opaquely — it needs the R0BF
  `.bin` the guest build writes next to the ELF. (#273)
- **IDL generation skips dependency source files the consumer's Rust edition cannot re-lex**,
  instead of aborting the build. (#253)
- **The GitHub Release body now includes the CHANGELOG entry.** (#252)

### 📦 Other

- CI tests each pull request merged onto current `main` rather than its possibly stale
  branch tip. (#272)
- CI authenticates the risc0 toolchain install (no more GitHub API rate-limit failures),
  installs `libpcsclite-dev` wherever `spel` is built, and fixes the weekly LEZ
  compatibility check, which had failed every run since July. (#277)
- End-to-end coverage for chained calls and witness exchange. (#267, #268)
- Workspace lint cleanup. (#254)

---

## v0.6.0 (2026-07-15)

### 💥 Breaking Changes

- **Upgrade to LEZ v0.2.0.** The Logos Execution Zone dependency moves to `v0.2.0`: the
  `nssa` / `nssa_core` crates are now `lee` / `lee_core`, and public transactions are signed
  over the `/LEE/v0.3` preimage the live testnet accepts. The wallet-home environment
  variable is **renamed `NSSA_WALLET_HOME_DIR` → `LEE_WALLET_HOME_DIR`** — update any
  scripts, CI, or FFI callers. (#238)

### ✨ Features

- **`Vec<String>` instruction arguments** — repeat a flag (`--tag a --tag b`) to build a
  `Vec<String>` argument for an instruction. (#189)

### 🐛 Fixes

- **LEZ v0.2.0 compatibility.** SPEL now builds against LEZ v0.2.0 and its public
  transactions are accepted by the live testnet — fixing both the `nssa_core`-not-found
  build break and the `InvalidSignature` rejection on public transactions. Verified
  end-to-end against `https://testnet.lez.logos.co/`. (#238; closes #234, #237, #247)
- **Deterministic IDL output.** Account helper types are emitted in a stable, name-sorted
  order, so the generated IDL is byte-identical across runs (previously randomized by
  `HashSet` iteration order — a source of spurious diffs and flaky committed-IDL checks).
  (#232)
- **Hardened ProgramId parsing.** `parse_program_id` now rejects `Public/`/`Private/`
  account ids and non-canonical base58 rather than silently reinterpreting them as a
  ProgramId, so a mistyped or wrong-encoding value errors instead of building a transaction
  against the wrong program. (#250; closes #243)

### ✅ Also resolved (fixed by the LEZ v0.2.0 upgrade)

- Wallet storage schema now matches the `wallet` CLI — SPEL reads `storage.json` created by
  the wallet without a deserialization error. (closes #235)
- Guest builds no longer pull `bonsai-sdk → reqwest → rustls → ring`; riscv32
  cross-compilation of programs using `spel-framework` is clean. (closes #165)

---

## v0.5.0 (2026-06-01)

### ✨ Features

- **`spel program-id`**: rename `inspect <FILE>` to `program-id` for clarity (1dc4dd0)
- **Rest-arg matching**: extend suffix matching beyond `_accounts`; derive rest-account args by name (#211, 276ae37, 9215bd2)
- **`--format hex|json`**: add output format flag to `decode`; unify `parse_bytes32` / `compute_pda_raw` (1dd5a0e)
- **`decode` feature gate**: make the `decode` module opt-in behind a Cargo feature; `base58` dep is only pulled in when enabled (#215, 2209515)
- **Workspace lint policy**: add rustfmt baseline, `clippy.toml`, and a `quality.yml` CI gate with per-crate lint configuration (dd4e505)

### 🐛 Fixes

- Fix `--format` flag missing from `program-id` subcommand after rename (ae84174)

### 📦 Maintenance

- Pin `logos-blockchain-circuits` setup script to a known-good commit in all CI workflows (25cd1f8)
- Retag LEZ dependency from `v0.2.0-rc3` to the equivalent published release `v0.1.2` (84f6cea)
- Normalize indentation in `logos_module_codegen.rs` (#216)

# Changelog

## v0.4.0 (2026-05-22)

### ✨ Features

**`spel-client-gen`: `--target logos-module` — Qt/QML Basecamp module scaffold from IDL (#209)**

Adds a new code generation target that emits a complete, compilable Qt/QML
Basecamp plugin directly from a SPEL IDL. Run once with `make ui-gen`,
customise the generated QML, then use `make ui-regen` on subsequent IDL
changes to preserve hand-written UI while regenerating the C++ backend.

Generated output (9 files):

- `src/{Class}Backend.h/cpp` — `QObject` with `Q_INVOKABLE` per instruction and `Q_PROPERTY` per state account; async FFI dispatch via `QFutureWatcher + QThreadPool`
- `src/{Class}Plugin.h/cpp` — Basecamp `IComponent` plugin with `Q_INIT_RESOURCE` for embedded QML
- `src/main.cpp` — standalone preview app entry point
- `qml/Main.qml` — sidebar + `StackLayout` UI: ACCOUNTS / INSTRUCTIONS / WALLET / SETTINGS sections
- `module.yaml` + `manifest.json` — logos-module-builder and Basecamp runtime metadata
- `CMakeLists.txt` — Qt6 CMake build wiring FFI `.so` and plugin + preview app targets

Key capabilities:

- **QSettings persistence** — `walletPath`, `sequencerUrl`, `programIdHex` persist across restarts; priority chain: QSettings → env var → compiled-in FFI constant (`{module}_program_id()`) → default
- **Account picker dropdown** — account-typed instruction fields show a RECENT (field history) + WALLET (live accounts) picker; non-account fields get a RECENT-only history dropdown
- **Field history** — per-field input history backed by `QSettings`, capped at 10 entries, deduplicated on save
- **TxPoller confirmation** — FFI waits for block inclusion via `TxPoller` before returning success; busy indicator stays active until then
- **`[u8; 32]` arg unification** — accepts base58 (`Public/`/`Private/` prefix), hex (`0x` prefix), or raw hex for any 32-byte instruction argument
- **`--module-name`** — overrides class/file/env-var names independently of the IDL `name` field (e.g. `--module-name lez_multisig` from a `multisig_program` IDL)
- **`--skip-ui`** — skips `qml/Main.qml` on re-generation; `make ui-regen` uses this automatically
- **`--ffi-lib-path`** — auto-wires `CMakeLists.txt` to the compiled FFI `.so`
- **Wallet page** — connection ping, account listing, account creation, on-demand Borsh account inspector
- **E2E test** — `e2e_logos_module_codegen` added to the framework test suite

**`spel pda`: resolve account seeds from CLI args (#194)**

`spel pda` now resolves seed values that reference instruction arguments
directly from the CLI, removing the need to pre-compute seed bytes manually.

**`generate_idl!`: scan path-dependency crates + qualified attribute form (#180)**

`#[account_type]` structs defined in path-dependency crates (common in
multi-crate workspaces) are now picked up by the macro. The qualified form
`#[spel_framework::account_type]` is also recognised.

### 🐛 Fixes

- Suppress spurious `r0vm` ImageID error in `make build` (#205)
- LEZ compat workflow: fix Cargo.lock extraction and sed escaping (#201)
- `spel init` E2E test: use `--owner` flag (was `--account`) (#206)
- Validity window test coverage and doc improvements (#203)

### 🧪 Tests & Docs

- Integration test for macro validity window pass-through (#202)
- Init E2E CI test exercising `spel init` with default flags (#185)
- README: troubleshooting section for `ring`/`riscv32` guest build failure (#181)

---

## v0.3.0 (2026-05-13)

### ✨ Features
expose execution context to instruction handlers (issue #172) (#182) (c4b7b0b)
extend SPEL macros to support private PDAs (#171) (529bf2a)
re-export nssa_core/nssa types from spel-framework prelude (#153) (e7135b8)
generate C FFI fetch functions + CI workflow cleanup (#156) (cd9d81a)
generate C FFI fetch functions for PDA account types (#154) (3cd5102)
support LEZ validity windows in program output (#139) (9e7f275)
--dry-run with full tx summary and JSON output (1dc31bf)
show seed inputs in PDA derivation output (665c5b8)
SpelOutput::execute() with auto-claim support (#126) (2384881)
add #[account_type] annotation for IDL-driven account inspection (#106) (62f91e2)

### 🐛 Fixes
exclude ProgramContext from runtime-generated IDL (#191) (582b452)
use branch=main for spel-framework default (issue #183) (#184) (ea2f998)
API stability for SpelOutput (issue #158) (#177) (ba6e87d)
harden path-dep account_type scanning (issue #173) (#175) (338129a)
collect #[account_type] types from path-dependency crates (#169) (577b802)
wrap generated extern "C" FFI functions with catch_unwind (#150) (5e943cc)
collect #[account_type] structs defined inside #[lez_program] module (#162) (d4e34f0)
unify IDL generation paths to include #[account_type] annotated types (#146) (82204ab)
strip Public/Private prefix in generated parse_account_id (#149) (3242f4a)
map lowercase 'string' IDL type to Rust 'String' (#148) (40dc8ed)
resolve config paths relative to spel.toml and clean up post-merge issues (fce4a0c)
clean up serializer after risc0 serde refactor (f36cfdf)
separate CLI flags from instruction args to avoid parsing conflicts (67af1e6)
parse PDA seed args through IDL type system (#129) (9005e9f)

## v0.2.0 (2026-04-01)

### 📦 Other
- fix(release): create issue with PR link instead of PR directly (#100) (8a67c6b)
- fix(release): delete stale remote branch before push (#99) (dc933d9)
- fix(release): fix broken YAML in gh pr create body (#98) (05ec85b)
- fix(release): use gh pr create instead of peter-evans action (#97) (93c9aff)
- fix(release): add logos-blockchain-circuits to release workflow (#96) (d3ccd60)
- ci(release): PR-based flow with categorized changelog (#95) (8f059c2)
- feat(spel-cli): detect Private/ prefix, build PrivacyPreservingTransaction (#92) (57201f6)
- feat: update to latest LEZ (ffcbc159) and fix spel-client-gen API (3621a26)
- rename: lez-* crates to spel-*, binary as spel (fixes #57) (034a39b)
- fix(e2e): update instruction count after adding PDA fixtures (600ea8a)
- test(fixture): add arg and multi-seed PDA examples to fixture program (9d2cd3c)
- fix(client-gen): use lez_framework_core::pda::compute_pda for correct PDA derivation (eb05263)
- feat(client-gen): generate PDA compute and state query helpers (2785438)
- fix(init): extract project name from path to support absolute paths (68e5f6a)
- feat(lez-cli): add `generate-idl` subcommand for runtime IDL generation (f4370bf)
- fix(cli)!: remove `-account` suffix (021041d)
- fix(init): fix scaffolded projects failing cargo risczero build (#73) (54fc4f4)
- feat: expose generic compute_pda() utility in lez-framework-core (bebe8c2)
- chore: add PR template with README checklist (b488a91)
- chore: add MIT and Apache-2.0 license files (aa7d5a1)
- chore: add PR template with README checklist (6dd72f6)
- feat: add `inspect` subcommand for account data decoding (#60) (c117260)
- chore: add PR template with README checklist (7cd8189)
- docs: add pda subcommand, Vec types, and --program-id flag to README (976d103)
- chore: update URLs for logos-co org transfer (3276fa8)
- docs: fix SPEL acronym — Smart Program Engine for Logos (233a066)
- docs: rename to SPEL, update README with acronym and ecosystem table (eefd20d)
