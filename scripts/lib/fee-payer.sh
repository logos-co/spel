# shellcheck shell=bash
# The funded account the e2e scripts pay fees from. Source it, then:
#
#     FEE_PAYER=$(lez_fee_payer "$WALLET_BIN")
#
# The accounts these tests create (program_loader segment and header accounts, fresh signers)
# hold nothing. LEZ's local genesis (lez/sequencer/service/networks/local.json) funds a public
# account whose secret is LEZ's published test secret (testnet_initial_state's first public
# account; LEZ's `just wallet-import-test-accounts` imports it too). A fresh wallet doesn't hold
# it, so import it into the wallet LEE_WALLET_HOME_DIR points at and print the account id the
# wallet reports. Debug networks only.
#
# The wallet reads its password from LEE_WALLET_PASSWORD; a fresh wallet is created under it.

LEZ_DEBUG_GENESIS_SECRET="10a26a9aec7d34b82364eeae45c5294dbb0a764b000b94eeb9b58511dc487c4d"

lez_fee_payer() {
    local wallet_bin="$1"
    "$wallet_bin" account import public --secret "$LEZ_DEBUG_GENESIS_SECRET" 2>&1 \
        | sed -n 's/.*Imported public account Public\/\([A-Za-z0-9]*\).*/\1/p' | tail -1
}
