# Gotchas and Common Mistakes

Lessons from using SPEL against LEZ's actor model. Read before scripting or debugging.

---

## Outcomes

### Check the exit code

The wallet simulates every send. A transaction that would be refused, by the program or by
LEZ's rules, isn't sent (it would still pay its fee): `spel send` prints `Refused in
simulation, so not sent: <reason>` and exits `2`. A transaction that is sent and included also
exits `2` when it reverted (state changed between simulation and inclusion: the fee is charged,
nothing else applies) or changed no declared actor (a legitimate no-op, a second
`initialize-holding`). Scripts must check the exit code; "included in block N" alone means
nothing. A private call whose wallet sync fails after inclusion exits `0` without showing what
changed: run `wallet account sync-private`, then `spel inspect`.

### Look a transaction up with `spel tx`

`spel tx <HASH>` says applied (`0`) or reverted (`2`), what fee it was charged (`charged`, from
the block's receipt; a reverted one pays too), and decodes the root call. Right after
submitting it may not be in a block yet: that's exit `1` unless `--wait`.

### Why was it refused?

The reason after `Refused in simulation` says. The usual causes:

1. an actor the conversation reaches isn't declared (`… neither a declared public actor nor
   private`; see below);
2. a needed signature is missing (`--signer`);
3. the program's own checks (`Guest panicked: insufficient balance`, wrong authority, wrong
   state);
4. a message to a fresh account that neither signs nor is otherwise admitted.

`--dry-run` shows exactly what was declared and who signs.

## Access lists

### Actors reached through state need `--actor`

`send` declares the root, each `--actor`, an actor on the root's program for each
`account_id` / `Option<account_id>` message field, and each signer. It can't see accounts a
program finds in state. Token `burn` reaches the holding's definition: without
`--actor <definition>` it is refused and burns nothing.

### Actors on another program need `@PROGRAM`

Field defaults are always on the root's program. An AMM message that reaches a token holding
needs `--actor <holding>@token`.

### Ids inside structs or vectors add no actors

Only top-level account fields do. Declare the rest with `--actor`.

### Over-declaring is harmless

An actor nothing reaches is accepted. When in doubt, declare it.

## Signers

### A signature authorizes actors, not an account

`--signer ACCOUNT` authorizes that account's actors in the access list, under every program;
`--signer ACCOUNT@PROGRAM` only that one. Any other actor of the account, including one reached
in simulation or a fee payer's, takes part unauthorized. The guardrail `send` prints lists what
each signature authorizes; read it when an account has actors under several programs.

### Signers are never inferred

A missing signer fails in the program (refused in simulation, exit `2`); an extra one lends
authority. `send` refuses a `--signer` whose key the wallet lacks before sending.

### The fee payer can be anyone in the wallet

`--fee-payer` may be outside the access list, but the wallet must hold its key. Its signature
covers the fee alone: a payer's actor in the call (a field's, say) stays unauthorized unless it's a
`--signer` too. A private call's payer is an owned private account, paying in the proof, or a
public account that is a `--signer` of one of the call's actors: on a private call its fee
signature is that actor's, and the authority isn't scoped to the fee (with `--signer PAYER@native`,
the call's programs can spend the payer's balance). Without a private `--signer` or `--fee-payer`,
the wallet picks one of its own. Accounts created by `spel deploy` (headers, segments) are in the
wallet but hold nothing. `deploy`, `upgrade` and `finalize` read `--fee-payer` as an account id: a
wallet label is refused there (`send` takes labels).

### A public account's key rotates with every nonce

On LEZ v0.4 each signature commits to the account's next key, which signs its next transaction.
The account's id comes from its initial key, so it never changes, and every key derives from the
account's secret: back an account up, or move it to another wallet, with `wallet account import
public --secret <HEX>`. The rotation is why a transaction signed in several wallets takes two
rounds of `spel sign` (every next key first, then the signatures), and why an exported file goes
stale once a signer sends anything else.

## Programs and IDLs

### A program is its address, not its ImageID

`spel deploy` prints the header account; that is the program id for `--program`, `@PROGRAM`,
spel.toml and PDA derivation. `spel program-id` prints the ImageID, which only identifies the
code. Every deploy gets a new address, which `spel deploy` records in the spel.toml entry whose
`binary` it deployed, replacing the old `address` (none matching: nothing written; several:
`--program` picks, else nothing written; `--no-save`: left alone). Don't mix ids across
deployments. `spel upgrade` keeps the address, so spel.toml stays as it is.
To change a deployed program's code and keep its address and state, `spel upgrade` it; the
header's key signs, so only the wallet that deployed it can, and not once it's immutable
(`deploy --immutable`, `upgrade --immutable`, `finalize`). `spel program-info` says which.

### An upgrade changes the ImageID

The address stays, but the ImageID is the new code's. A group private PDA derived afresh after
an upgrade gets another address (registered ones keep working). Rebuild local binaries: a
`--binary` or spel.toml `binary` that isn't the deployed code is skipped (with a warning), and
the program is loaded from the chain. `spel program-info NAME --verify` checks a build. The
argument after `--verify` is its binary unless it names a program (a spel.toml name or an
address that isn't a file): `--verify NAME` works too.

### Use the IDL of the program you address

Different programs' state layouts can decode into each other (an NFT master "decodes" as a
token holding). `send` and `inspect` refuse an IDL whose `name` differs from the program's
spel.toml name; with a raw program id SPEL can't check, so pass the right `--idl`.
`inspect ACCOUNT@name` loads that program's IDL from spel.toml unless `--idl` is given.

### The IDL's `name` is the spel.toml name

`generate-idl` names the IDL after the core crate's package name minus `_core` (`token_core` →
`token`; `token-core` stays `token-core`), or `--namespace`. It must equal the
`[programs.<name>]` it's used with: `send` and `inspect` refuse a mismatch, and `--root` without
a program finds it by that name.

### `send` takes its IDL from `--idl` or `--program`

`--root alice@token` sets the root's program but loads no IDL. With several spel.toml programs,
pass `--program token` (or `--idl`); otherwise `send` stops with "need an IDL".

### Never edit an IDL by hand

Regenerate it with `spel generate-idl`. Message tags are variant positions, so message enums are
append-only: inserting a variant changes every later tag, and deployed programs keep decoding
the old ones.

### Version 1 IDLs are refused

IDLs from the retired `#[lez_program]` framework (with `instructions`) are not readable;
regenerate from the core crate.

### Generation fails loudly on purpose

A `--message`, `--state` or `--events` name that doesn't exist, or a referenced type that
neither the crate, its path dependencies nor its imports lead to, fails the run. Fix the name rather than dropping the flag.

## Private calls

### A private PDA must be registered before it's used

The wallet can't find a private PDA from what it stores. Until `spel pda … --owner | --group …
--register` records it, `send` refuses it ("isn't an account this wallet can witness") and
`inspect` can't read it. For a PDA that already has history (joining an existing group vault),
add `--rescan`.

### Inference finds sync messages, not async credits

A private call's undeclared actors come from the wallet's simulation, one per retry. A sync
message to an undeclared actor stops the simulation, so it's found. An async credit to an
undeclared account isn't: it's left for its recipient. Declare `ACCOUNT@native` when the credit
should apply in the transaction (the caller's own balance, or a successor vault's), and name a
foreign private recipient with `--seal` / `--recover`.

### Seal from private execution, recover from public execution

A credit sent by a private actor (a private vault's balance) is sealed: `--seal DEST`. A credit
sent by a public actor can't be sealed, so it needs a recovery binding: `--recover DEST`, which
publishes its amount and sender. Using `--seal` for a public sender makes the transaction
revert.

### A public payee is declared, not sealed

`--seal` / `--recover` refuse a public account. Declare it under the program its credit goes
to (`--actor bob@token`, `--actor bob@native`): declaring `(bob, native)` doesn't deliver a
token credit to `(bob, token)`. Paying a brand-new public account from a private call is
refused in simulation with `UnadmittedPublicActor`: no transaction vouches for it. Fund it once
first.

### A credit to your own private account waits

`--seal <your own private account>` addresses it by its keys, so the credit is pending
(`wallet pending receive`), not applied in the transaction. To apply it in place, declare
`ACCOUNT@native` instead.

## Values

### Wide integers are strings in `inspect` output

`"balance": "700"`, not `700`: u64/u128 keep their precision in any JSON reader.

### Message fields: labels, `none`, JSON

Account fields take wallet labels in `send` (not in `encode`). `Option` fields take `none`.
Structs and enum payloads take JSON objects; quote them for the shell.

### Global options vs message fields

Options like `--type`, `--data`, `--program`, `--idl`, `--fee-payer` and `--binary` are read
anywhere before `--`. Put the message after `--` so a field with one of those names isn't taken
as a global option. Without it, `send` and `encode` stop when one after the message name matches
a field ("Put `--` before the message name"); one that matches no field is silently taken as the
global option. After `--`, a global option is an unknown field.

### A message named like a command

`spel --idl X -- <message> --help` runs the command when the message shares its name (`transfer`,
`inspect`, `tx`, …). `spel --idl X encode <message> --help` always shows the message.
