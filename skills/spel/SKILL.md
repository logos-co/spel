---
name: spel
description: "Use the SPEL CLI (logos-co/spel) with programs on LEZ's actor model. Use when: (1) generating an IDL from a program's core crate (`spel generate-idl`) or scaffolding one (`spel init`), (2) sending messages to actors (`spel send`: access lists, signers, dry runs), private calls (private accounts/PDAs, --seal, --recover) and multi-wallet signing (`--export`, `spel sign`, `spel submit`), (3) reading or decoding actor state (`spel inspect ACCOUNT@PROGRAM`) or looking up a transaction (`spel tx HASH`), (4) deploying, upgrading or finalizing a program and checking what is deployed (`spel deploy`, `spel upgrade`, `spel finalize`, `spel program-info`), (5) PDAs, blinded ids and native balance (`spel pda`, `spel blind`, `spel transfer`), (6) writing spel.toml, scripting spel against a sequencer, or interpreting its exit codes, or (7) any mention of spel, spel.toml, IDL v2, or spel-framework-core. Not for writing the program itself: actor programs are written against lee_core directly."
---

# SPEL

SPEL is the client toolchain for programs on LEZ's actor model. An actor is an
(account, program) pair; a program's handler receives one message for one actor. SPEL:

- generates an **IDL v2** (messages, state, events, types) from a program's **core crate**, with
  no annotations in the program;
- **sends** one message to an actor, declaring the actors the transaction may touch and the
  accounts that sign, and reports what changed; with a private account or a sealed credit it
  sends a **privacy-preserving transaction**, inferring the actors from the wallet's simulation;
- **reads** an actor's state, public or private, and decodes it through the IDL;
- **deploys**, **upgrades** and **finalizes** programs through LEZ's program loader, shows what
  is deployed (`program-info`), and **scaffolds** one (`spel init`, a counter);
- looks up a transaction (`tx`); exports a public one for other wallets to `sign`, then `submit`s it;
- derives and registers **private PDAs** (`pda --owner | --group --register`), blinds ids
  (`blind`), and moves native balance (`transfer`).

The old `#[lez_program]` guest framework and instruction calls are retired. Client generation (`spel-client-gen`) is not ported yet.

## References

- **[references/quickstart.md](references/quickstart.md)** — generate, deploy, send, inspect, end to end. Read when setting up a program or recalling the sequence.
- **[references/cli-ref.md](references/cli-ref.md)** — every command, flag, value format and exit code. Read when constructing commands.
- **[references/gotchas.md](references/gotchas.md)** — access lists, signers, refusals, addresses vs ImageIDs. Read before scripting or debugging.

## Core workflow

1. **IDL:** `spel generate-idl <core-crate> --message Message --state <StateType> --events event > <name>-idl.json`
   (flags optional when the crate has `#[message]`/`#[state]`/`#[event]` markers). The IDL's `name` is
   the crate's package name minus `_core` (or `--namespace`).
2. **Name it:** `spel.toml` with `[programs.<name>]` (`<name>` = the IDL's `name`), `idl = "<name>-idl.json"`,
   `binary = "<guest>.bin"`; wallet labels for accounts.
3. **Deploy:** `ADDR=$(spel --program <name> deploy --fee-payer <funded-account-id>)`; prints the address
   (the program's id from then on) and records it as that entry's `address`.
4. **Send:** `spel --program <name> send --root <account> --signer <account> -- <message> --<field> <value>`
5. **Read:** `spel inspect <account>@<name>`; `spel tx <hash>` for what a transaction did.

## Critical rules

- **The access list is explicit.** LEZ refuses a message to an undeclared actor. `send` declares
  the root, each `--actor`, account-typed message fields (on the root's program) and signers.
  Actors reached only through state need `--actor` (a token `burn` needs `--actor <definition>`);
  actors on another program need `--actor ACCOUNT@PROGRAM`.
- **Signers are never inferred.** Authority is per actor: `--signer ACCOUNT` authorizes that
  account's declared actors, under every program; `--signer ACCOUNT@PROGRAM` only that actor.
- **Private calls** (an actor that is `Private/…`, a private label, `--seal`, or `--recover` to an unbound recipient) need
  no binary: each program it runs is loaded from the chain, or from a `--binary` / spel.toml
  `binary` whose ImageID matches the deployed code. Only `--signer` authorizes, as in
  public calls: a private signer through the wallet's authorization key. A private root or
  `--actor` alone can be credited, not debited. A private PDA only by its program's seed grant
  (`--signer` refuses it). A private PDA must be registered first (`spel pda … --owner | --group … --register`).
  Undeclared actors reached by sync messages are inferred from simulation and added without
  authority, on a signer's account too. An async credit's destination isn't inferred: declare `ACCOUNT@native`, or
  use `--seal DEST` (from private execution) / `--recover DEST` (from public execution) for a
  private recipient, one per recipient. A public recipient isn't sealed: declare it,
  `--actor bob@token`. A private call's fee comes from a private `--signer`, `--fee-payer`, or
  an owned private account the wallet picks; a public `--fee-payer` must also be a `--signer` of
  an actor in the call, which the call's programs can then act for (`PAYER@native`: its balance). `keys:FILE` in an account field fills in the derived id
  only; it doesn't seal.
- **Check the exit code.** `send`'s exit code: `0` changed, `2` nothing changed (refused in
  simulation, so not sent, with the reason printed; stopped before sending; reverted on
  inclusion, fee charged; or a no-op), `1` error. `tx`, `submit`, `transfer`: `2` reverted.
  `program-info --verify`: `2` mismatch.
- **A program is its address,** the header account `spel deploy` prints, not its ImageID
  (`spel program-id`). Each deploy gets a new address, recorded in the spel.toml entry whose `binary` it deployed. `spel upgrade` keeps
  the address (new code, same state); only the deploying wallet can, until `spel finalize`
  (or `--immutable`). `spel program-info [NAME] [--verify]` shows what is deployed and whether a
  local build matches it. `deploy`/`upgrade`/`finalize` take `--fee-payer` as an id, not a label.
- **Regenerate, never hand-edit, the IDL.** Message tags are variant positions; message enums
  are append-only.
- **Use a matching IDL.** `send`/`inspect` refuse an IDL whose `name` differs from the program's
  `spel.toml` name; with a raw program id the IDL you pass is trusted. `send` gets its IDL from
  `--idl`/`--program` (or the only spel.toml program), never from `--root A@NAME`.
- `spel` needs `LEE_WALLET_HOME_DIR` (and `LEE_WALLET_PASSWORD` for an encrypted wallet).
