# Quickstart: core crate to messages on chain

Uses lez-programs' token program; any actor program with a core crate works the same way.

## 0. Prerequisites

- `cargo install --path spel-cli` (from the spel repo)
- a running LEZ sequencer; `LEE_WALLET_HOME_DIR` → a wallet with a funded account (`$PAYER`, its
  id: `deploy` doesn't take labels)
- the guest binary (lez-programs: `make build-programs` → `target/guest/token.bin`)

## 1. Generate the IDL

```bash
spel generate-idl programs/token/core --message Message --state TokenState --events event \
  > artifacts/token-idl.json
```

The core crate needs no annotations. Doc comments become help text. A missing name fails.
The IDL's `name` is `token` (crate `token_core` minus `_core`): the spel.toml name below.

## 2. Configure

```toml
# spel.toml
[programs.token]
idl = "artifacts/token-idl.json"
binary = "target/guest/token.bin"
```

```bash
for n in usdc alice bob; do wallet account new public --label $n; done
```

## 3. Deploy

```bash
ADDR=$(spel --program token deploy --fee-payer $PAYER)
```

`$ADDR` is the program's id from now on (not the ImageID). spel writes it into the
`[programs.token]` entry (the one whose `binary` was deployed; `--no-save` to skip). New deploy →
new address; `spel --program token upgrade --fee-payer $PAYER` replaces the code at the same one.

## 4. Send

```bash
# Create: the definition actor on usdc, the supply to alice; both sign
spel --program token --fee-payer $PAYER send --root usdc --signer usdc --signer alice -- \
  new-definition --name USDC --total-supply 1000 --mint-authority usdc --holding alice

# bob opts in, then receives
spel --program token send --root bob --signer bob -- initialize-holding --definition usdc
spel --program token send --root alice --signer alice -- transfer --to bob --amount 300

# the definition mints (it is its own authority)
spel --program token send --root usdc --signer usdc -- mint --definition usdc --to bob --amount 50

# burn reaches the definition, which no field names: declare it
spel --program token send --root bob --signer bob --actor usdc -- burn --amount 20
```

Each `send` prints the access list and what each signature authorizes, then the actors that
changed and the fee it was charged, and prints the transaction hash on stdout (`spel tx <hash>` shows it again). Check
the exit code: `0` changed, `2` refused (with the reason), reverted or a no-op, `1` error.

## 5. Read

```bash
spel inspect alice@token     # {"Holding": {"balance": "700", "definition_id": "…"}}
spel inspect usdc@token      # {"Definition": {"name": "USDC", "total_supply": "1030", …}}
spel inspect alice@native    # {"balance": "…"}
spel inspect alice           # one spel.toml program: same as alice@token
```

## 6. Preview without sending

```bash
spel --program token send --root alice --signer alice --dry-run -- transfer --to bob --amount 1
spel --program token send --root alice --signer alice --dry-run=json -- transfer --to bob --amount 1 | jq .actors
spel --idl artifacts/token-idl.json encode transfer --to <id> --amount 1
```
