#!/usr/bin/env bash
# End-to-end smoke test: `spel init` → guest build → IDL → deploy → public sends (dry runs,
# `encode`, a refused unsigned call) → `spel transfer` and private sends → tx lookups →
# program-info → upgrade (refused from another wallet and for the deployed code) → finalize,
# against a local standalone sequencer.
#
# Usage: LEZ_DIR=<logos-execution-zone checkout> scripts/smoke-test.sh [WORK_DIR]
#
# Needs Docker and cargo-risczero (the guest builds in Docker), the r0vm 3.1 server (rzup; the
# sequencer and private sends prove with it), python3 and curl, and in LEZ_DIR,
# checked out at the LEZ version spel links (the tag or rev in spel-cli/Cargo.toml), a standalone
# sequencer and the wallet:
#
#     cargo build --release --features standalone -p sequencer_service
#     cargo build --release -p wallet
#
# Environment:
#   LEZ_DIR         the LEZ checkout (required)
#   SEQUENCER_BIN   default: $LEZ_DIR/target/release/sequencer_service
#   WALLET_BIN      default: $LEZ_DIR/target/release/wallet, else `wallet` on PATH
#   SPEL_BIN        default: built from this checkout (release)
#   SPEL_INIT_ARGS  `spel init` flags (spel-attrs, and --lez-tag/--lez-rev when LEZ_DIR isn't
#                   at `spel init`'s default tag); default: --spel-path <this checkout>
#   WORK_DIR        default: ${TMPDIR:-/tmp}/spel-smoke
#
# Everything it writes (project, sequencer home, wallet home, logs) stays in WORK_DIR, which
# it recreates. The sequencer listens on 127.0.0.1:3040, where LEZ's debug wallet config points.

set -euo pipefail

# shellcheck source=lib/e2e.sh
source "$(dirname "$0")/lib/e2e.sh"
e2e_init SMOKE "${TMPDIR:-/tmp}/spel-smoke" "$@"
e2e_scaffold smoke-counter
e2e_chain
e2e_deploy

# ─── Public ───────────────────────────────────────────────────────────────

log "Public sends..."
step new-alice "$WALLET_BIN" account new public --label alice
send 0 public-increment send --root alice --signer alice --fee-payer "$FEE_PAYER" -- increment --by 2
send 0 public-increment-2 send --root alice --signer alice --fee-payer "$FEE_PAYER" -- increment --by 3
count_is "alice@$PROGRAM" 5
# A dry run prints the plan and sends nothing.
send 0 public-dry-run send --root alice --signer alice --fee-payer "$FEE_PAYER" --dry-run -- increment --by 1
grep -q "Dry run: nothing sent." "$LOG_DIR/public-dry-run.log" || fail "public-dry-run: no dry-run notice"
send 0 public-dry-run-json send --root alice --signer alice --fee-payer "$FEE_PAYER" --dry-run=json -- increment --by 1
step encode "$SPEL_BIN" encode increment --by 1
python3 - "$LOG_DIR/public-dry-run-json.log" "$(tail -1 "$LOG_DIR/encode.log")" <<'PY' \
    || fail "unexpected dry-run plan (see $LOG_DIR/public-dry-run-json.log)"
import json, sys
plan = json.load(open(sys.argv[1]))
assert plan["message"]["name"] == "Increment", plan["message"]
assert plan["message"]["hex"] == sys.argv[2].strip().removeprefix("0x"), (plan["message"], sys.argv[2])
assert len(plan["signers"]) == 1 and plan["fee_payer"], plan
assert not plan["private"], plan
PY
count_is "alice@$PROGRAM" 5
# Without --signer the counter refuses (it asserts authorization): refused in simulation, exit 2.
send 2 public-unsigned send --root alice --fee-payer "$FEE_PAYER" -- increment --by 1
count_is "alice@$PROGRAM" 5

# ─── Private ──────────────────────────────────────────────────────────────

log "Private sends..."
step new-carol "$WALLET_BIN" account new private --label carol
# A private call pays its fee from a private account, so fund carol first.
step fund-carol "$SPEL_BIN" transfer --from "$FEE_PAYER" --to carol --amount 1000000000
send 0 private-increment send --root carol --signer carol -- increment --by 7
count_is "carol@$PROGRAM" 7
send 2 private-unsigned send --root carol -- increment --by 1
count_is "carol@$PROGRAM" 7

# ─── Transactions ─────────────────────────────────────────────────────────

log "Transactions..."
# send prints the hash on stdout, its own line in the step's log.
tx_hash() {
    grep -E '^[0-9a-f]{64}$' "$LOG_DIR/$1.log" | tail -1
}
# Expect `spel tx HASH --format json` to satisfy $2 (a Python expression on `tx`).
tx_is() {
    local hash="$1" check="$2"
    "$SPEL_BIN" tx "$hash" --format json > "$LOG_DIR/tx.log" 2>&1 \
        || { cat "$LOG_DIR/tx.log" >&2; fail "spel tx $hash failed"; }
    python3 -c 'import json, sys; tx = json.load(open(sys.argv[1])); sys.exit(not eval(sys.argv[2]))' \
        "$LOG_DIR/tx.log" "$check" || fail "spel tx $hash: expected $check (see $LOG_DIR/tx.log)"
}
PUBLIC_TX="$(tx_hash public-increment)"
[ -n "$PUBLIC_TX" ] || fail "no hash in $LOG_DIR/public-increment.log"
tx_is "$PUBLIC_TX" "tx['status'] == 'applied' and tx['kind'] == 'public' \
    and tx['root']['message']['name'] == 'Increment' and tx['root']['message']['fields']['by'] == '2' \
    and tx['root']['label'] == 'alice' and any(s['label'] == 'alice' for s in tx['signers']) \
    and tx['fee']['account'] == '$FEE_PAYER' \
    and int(tx['charged']['total']) > 0 \
    and int(tx['charged']['total']) + int(tx['charged']['refund']) <= int(tx['fee']['max_fee'])"
step tx-text "$SPEL_BIN" tx "$PUBLIC_TX"
grep -q "applied in block" "$LOG_DIR/tx-text.log" || fail "tx: no status line (see $LOG_DIR/tx-text.log)"
grep -q "^charged   " "$LOG_DIR/tx-text.log" || fail "tx: no charged line (see $LOG_DIR/tx-text.log)"
grep -q "^Fee charged: " "$LOG_DIR/public-increment.log" \
    || fail "public-increment: send didn't report its fee (see $LOG_DIR/public-increment.log)"
PRIVATE_TX="$(tx_hash private-increment)"
[ -n "$PRIVATE_TX" ] || fail "no hash in $LOG_DIR/private-increment.log"
tx_is "$PRIVATE_TX" "tx['status'] == 'applied' and tx['kind'] == 'private' \
    and tx['private']['actions'] >= 1 and int(tx['charged']['total']) > 0"
expect_exit tx-unknown 1 "$SPEL_BIN" tx "$(printf '0%.0s' $(seq 64))"
grep -q "isn't in any block" "$LOG_DIR/tx-unknown.log" \
    || fail "tx-unknown: wrong reason (see $LOG_DIR/tx-unknown.log)"

# ─── Upgrade ──────────────────────────────────────────────────────────────

log "Upgrade..."
ADDRESS="$(sed -n 's/^address = "\(.*\)"/\1/p' spel.toml)"
BINARY="guest/target/riscv32im-risc0-zkvm-elf/docker/$PROGRAM.bin"
OLD_IMAGE="$("$SPEL_BIN" program-id "$BINARY" --format hex)"

# Expect `program-info --format json`'s field $1 (a Python expression on `info`) to be true;
# the rest are program-info's arguments, logged as program-info.log.
info_is() {
    local check="$1"; shift
    "$SPEL_BIN" program-info --format json "$@" > "$LOG_DIR/program-info.log" 2>&1 \
        || { cat "$LOG_DIR/program-info.log" >&2; fail "program-info $* failed"; }
    python3 -c 'import json, sys; info = json.load(open(sys.argv[1])); sys.exit(not eval(sys.argv[2]))' \
        "$LOG_DIR/program-info.log" "$check" \
        || fail "program-info $*: expected $check (see $LOG_DIR/program-info.log)"
}
info_is "info['image_id'] == '$OLD_IMAGE' and not info['immutable'] and info['upgradable_by_this_wallet'] \
    and info['name'] == '$PROGRAM' and len(info['segments']) >= 1" --verify
step program-info-text "$SPEL_BIN" program-info "$ADDRESS" --verify
grep -q "is the deployed code" "$LOG_DIR/program-info-text.log" \
    || fail "program-info: not verified (see $LOG_DIR/program-info-text.log)"

# Another wallet doesn't hold the header's key: refused before anything is paid.
e2e_wallet "$WORK_DIR/wallet-b"
FEE_PAYER_B="$(lez_fee_payer "$WALLET_BIN")"
[ -n "$FEE_PAYER_B" ] || fail "couldn't import the funded debug account into wallet B"
info_is "not info['upgradable_by_this_wallet']"
expect_exit upgrade-other-wallet 1 "$SPEL_BIN" upgrade --fee-payer "$FEE_PAYER_B"
grep -q "only the wallet that deployed it" "$LOG_DIR/upgrade-other-wallet.log" \
    || fail "upgrade-other-wallet: wrong reason (see $LOG_DIR/upgrade-other-wallet.log)"
e2e_wallet "$WORK_DIR/wallet"

# The deployed code again: nothing to upload.
expect_exit upgrade-same 1 "$SPEL_BIN" upgrade --fee-payer "$FEE_PAYER"
grep -q "the code already deployed" "$LOG_DIR/upgrade-same.log" \
    || fail "upgrade-same: wrong reason (see $LOG_DIR/upgrade-same.log)"

# Version 2 counts tenfold.
sed -i.bak 's/checked_add(by)/checked_add(10 * by)/' "${PROGRAM}_program/src/lib.rs"
rm -f "${PROGRAM}_program/src/lib.rs.bak"
grep -q 'checked_add(10 \* by)' "${PROGRAM}_program/src/lib.rs" || fail "couldn't change the counter"
step guest-rebuild make build
NEW_IMAGE="$("$SPEL_BIN" program-id "$BINARY" --format hex)"
[ "$NEW_IMAGE" != "$OLD_IMAGE" ] || fail "the rebuilt guest has the old ImageID"
# Not deployed yet: the local build isn't the deployed code.
expect_exit program-info-stale 2 "$SPEL_BIN" program-info --verify
grep -q "is not the deployed code" "$LOG_DIR/program-info-stale.log" \
    || fail "program-info-stale: wrong verdict (see $LOG_DIR/program-info-stale.log)"

"$SPEL_BIN" upgrade --fee-payer "$FEE_PAYER" > "$LOG_DIR/upgrade.out" 2> "$LOG_DIR/upgrade.log" \
    || { tail -40 "$LOG_DIR/upgrade.log" >&2; fail "upgrade failed (see $LOG_DIR/upgrade.log)"; }
[ "$(cat "$LOG_DIR/upgrade.out")" = "$ADDRESS" ] \
    || fail "upgrade printed $(cat "$LOG_DIR/upgrade.out"), expected the unchanged address $ADDRESS"
log "  $ADDRESS: ImageID $OLD_IMAGE → $NEW_IMAGE"
info_is "info['image_id'] == '$NEW_IMAGE' and info['verify']['matches']" --verify
# The state stays; the new code runs, in public and in private calls (spel.toml's binary is v2).
send 0 upgraded-public send --root alice --signer alice --fee-payer "$FEE_PAYER" -- increment --by 1
count_is "alice@$PROGRAM" 15
send 0 upgraded-private send --root carol --signer carol -- increment --by 1
count_is "carol@$PROGRAM" 17

log "Finalize..."
step finalize "$SPEL_BIN" finalize --fee-payer "$FEE_PAYER"
info_is "info['immutable'] and not info['upgradable_by_this_wallet'] and info['image_id'] == '$NEW_IMAGE'"
expect_exit upgrade-immutable 1 "$SPEL_BIN" upgrade --fee-payer "$FEE_PAYER"
grep -q "is immutable" "$LOG_DIR/upgrade-immutable.log" \
    || fail "upgrade-immutable: wrong reason (see $LOG_DIR/upgrade-immutable.log)"
expect_exit finalize-again 1 "$SPEL_BIN" finalize --fee-payer "$FEE_PAYER"
grep -q "is immutable" "$LOG_DIR/finalize-again.log" \
    || fail "finalize-again: wrong reason (see $LOG_DIR/finalize-again.log)"

log "🎉 Smoke test passed. Logs: $LOG_DIR"
