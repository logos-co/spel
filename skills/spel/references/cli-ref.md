# CLI Reference

Condensed cheatsheet for `spel`. The full reference is `docs/reference/cli.md`.

## Invocation

```bash
spel [GLOBAL OPTIONS] <COMMAND> [ARGS]
```

Global options are read anywhere before a `--`; after it nothing is. Put `--` before `send`'s or
`encode`'s message name so message fields stay the message's.

| global option | meaning |
| --- | --- |
| `-i, --idl <FILE>` | IDL v2 file (overrides spel.toml) |
| `-p, --program <NAME\|ADDRESS>` | spel.toml program (also loads its IDL) or a program address |
| `--fee-payer <ACCOUNT>` | pays fees (`send`, `deploy`, `upgrade`, `finalize`); may be outside the access list; the wallet must hold its key; a private call's payer is an owned private account, or a public one that is a `--signer` of an actor in the call. `deploy`/`upgrade`/`finalize`: an id (base58/hex), not a label |
| `-t, --type <TYPE>` | `inspect`: decode as this type |
| `-d, --data <HEX>` | `inspect`: decode offline |
| `--format <F>` | `program-id`: `text\|hex\|json`; `program-info`, `tx`: `text\|json` |
| `--binary <FILE>` | a program's `.bin`, repeatable: local copies for private calls (matched by ImageID, else loaded from chain); `deploy`/`upgrade` take one; `program-info --verify`'s default |

Accounts: base58, hex, `Public/<id>`, `Private/<id>`, or a wallet label. Programs: an address,
a spel.toml name, or `native` (an account's balance). Actors: `ACCOUNT@PROGRAM`.

## spel.toml

```toml
[programs.token]
address = "<header account from spel deploy>"
idl     = "artifacts/token-idl.json"
binary  = "target/guest/token.bin"      # optional: deploy default; local copy for private calls
core    = "programs/token/core"         # optional: the crate `generate-idl` reads

[programs.token.idl-gen]                # optional: generate-idl names; flags win
message = "Message"
state   = "TokenState"                  # or a list for several untagged state types
events  = "event"
# namespace = "token"                   # the IDL's name; default: the crate name minus `_core`
```

One `[programs.x]` (or an unnamed `[program]`, exclusive with `[programs]`) is selected
automatically; with several, pass `--program <name>`. Only `[programs.<name>]` names work with
`--program` and load `inspect`'s IDL; a `[program]` table goes by its IDL's `name` in output and
in `send`'s `ACCOUNT@NAME`. `inspect ACCOUNT@<name>` loads that program's
IDL unless `--idl` is given; `send --root A@<name>` doesn't: the IDL comes from `--idl` or
`--program` (or the one program).

## Commands

### send

```bash
spel --program token send --root alice --signer alice -- transfer --to bob --amount 300
spel --program token send --root bob --signer bob --actor usdc -- burn --amount 20
spel --program token send --root alice --signer alice --dry-run=json -- transfer --to bob --amount 1
```

| flag | meaning |
| --- | --- |
| `--root A[@P]` | receiving actor (required). Program: `@P`, else `--program` (or the one spel.toml program), else the spel.toml program named like the IDL |
| `--actor A[@P]` | declare another actor (repeatable); replaces the field default for that account |
| `--signer A[@P]` | authorize an account's declared actors, or with `@P` that one actor (repeatable): public signs, private uses the wallet's authorization key; the wallet must hold the key |
| `--co-signer A` | a public signer whose key is in another wallet (repeatable); needs `--export` |
| `--export FILE` | write the public transaction (fee measured, our signers signed) instead of sending |
| `--seal D` / `--recover D` | a credit to private recipient `D` (a wallet account or `keys:FILE`), sealed (from private execution) or with a recovery binding (from public execution); makes the call private, except a `--recover` whose recipient is already bound on chain (then, with nothing else private, the call is public and a public account pays its fee; a dry run without a wallet counts it as unbound). A public recipient is refused: declare it, `--actor bob@token` |
| `--no-auto-actors` | no actors from message fields (public) or from simulation (private) |
| `--gas-limit N` | gas limit for this call |
| `--dry-run[=json]` | print, don't send (works without a wallet on raw ids); not with `--export` |

Message names: kebab-case, snake_case or the variant name. Fields: `--<field>` in kebab-case;
unknown fields are refused. `spel --idl X encode <message> --help` shows a message (`spel --idl X
-- <message> --help` too, unless the name is a spel command, like `transfer`).

`--dry-run=json` (stdout): `message` {`name`, `tag`, `hex`}, `root` {`account`, `program`},
`actors` [{`account`, `program`, `authorizes`, `private`, `pda`, `reason`}], `signers`,
`fee_payer`, `private`, `seal`, `recover`, `recover_bound`.

Private calls (a private actor, `--seal`, or a `--recover` to an unbound recipient): the programs they run are loaded
from matching local binaries or the chain; only
`--signer` authorizes, as in public calls (a private root or `--actor` alone can be credited,
not debited; a private PDA only through its program's seed grant, so `--signer` refuses it);
actors reached by sync messages are inferred from simulation and added without authority
(`+ … reached in simulation`), a signer's account's too; a ninth one stops the send (exit 2)
with the declaring command; an async credit's destination isn't inferred (declare
`ACCOUNT@native`, or `--seal`/`--recover`, one per recipient). `keys:FILE` in an account field
gives the program the id only; seal it explicitly.

```bash
spel --program payroll send --root seat --signer seat -- open --treasury treasury --period-ms 60000
spel --program payroll send --root seat --signer seat --seal keys:emp1.keys -- pay --employee keys:emp1.keys
spel --program payroll send --root seat --signer seat --actor seat@native -- withdraw --amount 500
```

Exit codes: `0` included and changed (a private call whose wallet sync failed also exits `0`,
without the diff); `2` nothing changed (refused in simulation and not sent, reason printed; a
private call stopped before sending; reverted, fee charged; or included as a no-op); `1` error
or not included. stdout: the transaction hash only (printed once included).

Several wallets: export, then two rounds of `sign` (every signature covers every signer's next
key, so all next keys go in first), then submit.

```bash
spel send --root alice --co-signer alice --fee-payer payer --export tx.json -- increment --by 4   # wallet A: payer's next key
spel sign tx.json [--yes]        # wallet B: shows the decoded message, adds alice's next key, alice signs
spel sign tx.json [--yes]        # wallet A: the payer signs
spel submit tx.json              # any wallet: 0 included, 2 reverted, 1 refused (unsigned, tampered)
```

`sign` adds what its wallet can (next keys; signatures once every next key is in) and prints
who's next; it refuses a stale file (a nonce moved), a signature that doesn't verify, and a
wallet with nothing to add. The file is version 4 (it records the zone its signatures bind).
The payer (`--fee-payer`, else the first signer) signs too. Public calls only (a private call
is refused); refused in simulation exits `2`, nothing written. `sign` without a terminal needs
`--yes` (else exit `1`); it decodes with the root program's spel.toml IDL, else `--idl`. A file
goes stale when a signer's nonce moves.

### inspect

```bash
spel inspect alice@token                       # decoded state, or null
spel --program token inspect alice             # same
spel inspect alice                             # no program selected (no --program, IDL or single spel.toml program): {"<program>": "<hex>"} per program with state
spel --idl token.json inspect x --data <hex>   # offline
spel inspect usdc@token --type TokenDefinition
spel --program payroll inspect treasury           # a private account: synced, then decrypted
spel inspect seat@native                         # {"balance": "…"}
```

Program: `@P`, else `--program` (or the one spel.toml program), else the spel.toml program
named like the IDL; none: the listing. stdout: the decoded JSON, `null` for no state, hex
without an IDL or with several state types and no `--type`. A private account is synced first;
a private PDA must be registered.

### encode

```bash
spel --idl token.json encode transfer --to <id> --amount 300    # Borsh hex, no chain
```

### generate-idl

```bash
spel generate-idl [<CRATE_DIR>] [--message <ENUM>] [--state <TYPE>]... [--events <MODULE>] [--namespace <NAME>]
spel generate-idl --program token > artifacts/token-idl.json   # everything from spel.toml
```

Values not given come from the `--program` entry's `core` and `[idl-gen]` (or the default
program when no `<CRATE_DIR>` is given). The IDL lists the state types in `state_types`;
repeat `--state` (or give a list in `[idl-gen]`) for several untagged ones, and `inspect` then
prints hex and the candidates until `--type` picks one. Without a named message enum, state
type or events module, the ones the core crate marks are used (crate `spel-attrs`, inert
attributes): `#[message]` on the enum, `#[state]` on the state types, `#[event]` on the trait
the events implement. Names win, with a warning if they differ. No events module and no
marked trait means no events. Markers behind a feature count too
(`#[cfg_attr(feature = "idl", spel_attrs::message)]`, `spel-attrs` optional).

### init

```bash
spel init my-counter [--lez-tag T | --lez-rev R] [--spel-tag T | --spel-rev R | --spel-path DIR] [--spel-git URL]
cd my-counter && make build idl && make deploy FEE_PAYER=<funded>
```

A counter: `<snake>_core` (markers behind feature `idl`), `<snake>_program` (handler, host
tests), `guest/` (risc0, Docker build), spel.toml, Makefile (`build`, `idl`, `deploy`, `test`).
Defaults: LEZ `v0.4.1`, spel-attrs at this spel's commit.

### tx

```bash
spel tx <HASH> [--wait] [--format json]   # block, applied/reverted (exit 0/2; 1 not found), fee charged, decoded call
```

Not in a block yet: exit `1`, unless `--wait`. The root call is decoded with the spel.toml IDL
of the program it calls, else `--idl`. A private transaction shows its public part only (public
root call if any, public actors, signers) and counts of private actions, sealed messages,
recovery bindings, crossings. JSON: `hash`, `block`, `status` (`applied`/`reverted`), `bedrock`,
`kind` (`public`/`private`), `root` {`account`, `label`, `program`, `program_name`,
`message_hex`, `message` {`name`, `fields`, `idl`}}, `actors` [{…, `authorized`}], `signers`
[{…, `nonce`}], `fee`, `private` {`actions`, `sealed_messages`, `recovery_bindings`,
`boundary_crossings`}.

### deploy, upgrade, finalize, program-info, program-id, pda, idl

```bash
ADDR=$(spel deploy target/guest/token.bin --fee-payer <funded-id> [--immutable] [--no-save])   # records ADDR in the entry with that binary
spel --program token upgrade [BINARY] --fee-payer <funded-id> [--immutable]   # new code, same address; stdout: the address
spel --program token finalize --fee-payer <funded-id>       # immutable, code unchanged
spel program-id target/guest/token.bin --format hex        # ImageID, not the address
spel program-info token [--verify [BIN]] [--format json]   # deployed ImageID, segments, mutable, upgradable here; verify exits 2 on mismatch
spel --program <P> pda vault <64-hex-seed>                 # public PDA from raw seeds
spel -p <P> pda account:seat --owner seat --register --label treasury       # private PDA, owner's keys
spel -p <P> pda 0x<seed> --group g1 --register --label vault                # private PDA, a group's keys
spel blind <BASE> <FACTOR> [--hex]                         # AccountId::blinded; factor may be le64:N
spel transfer --from seat --to treasury --amount 1000      # native balance, public or private
spel --program payroll transfer --from alice --to pda:account:boss --amount 1000   # a public PDA (first deposit needs pda:)
spel --idl token.json idl                                  # print the IDL
spel --idl token.json                                      # help with the IDL's messages
```

`deploy`: BINARY defaults to the selected spel.toml program's `binary`; the address goes in the
entry whose `binary` is that file (several: `--program` picks; none: nothing written). `upgrade`
/ `finalize`: the program is `--program` or the spel.toml program's `address`; refused before
paying when it's immutable, this wallet lacks the header's key, or (`upgrade`) the binary is the
deployed code. `program-info`: after `--verify` comes its binary, unless the argument names a
program (a spel.toml name or address, not a file), so `--verify token` works; JSON: `address`, `name`, `image_id`, `immutable`, `segments`,
`bytecode_bytes`, `upgradable_by_this_wallet`, `verify` {`binary`, `image_id`, `matches`}.
PDA seeds (`pda`, `pda:`): `account:<label|id>`, 64 hex (`0x` optional), or a string ≤ 32 bytes;
one seed is the seed, several are SHA-256'd together. `transfer`: `--to` also takes
`keys:FILE` (the credit waits for its owner); exit `2` reverted.

## Value formats

| type | value |
| --- | --- |
| integers (signed too) | decimal |
| `bool` | `true`/`false` (`1`/`0`, `yes`/`no`); a bare flag is `true` |
| `account_id` | base58/hex; label or `keys:FILE` in `send` |
| `Option<T>` | value or `none` (`null`) |
| `[u8; N]` | hex (2N chars) or a string ≤ N bytes |
| `Vec<u8\|u32\|u64\|u128\|bool>` | `1,2,3` |
| `Vec<[u8; 32]>`, `Vec<account_id>` | comma-separated ids (labels, `keys:FILE` in `send`) |
| `Vec<string>` | repeat the flag (the only one that repeats; others given twice are an error) |
| struct | JSON object: `'{"standard":"Simple","uri":"ipfs://x","creators":"me"}'` |
| enum | `Variant` or `{"Variant": {…}}` |

`inspect` JSON: u64/u128 as strings, account ids base58, byte arrays hex, enums `{"Variant": …}`.
