# SPEL Reference

Reference for SPEL, the client toolchain for programs on LEZ's actor model.

For a guided walkthrough, see the [Tutorial](../tutorial.md).

---

## Reference Pages

- [**CLI**](cli.md) — every `spel` command (`init`, `generate-idl`, `send`, `sign`, `submit`, `tx`, `inspect`, `encode`, `deploy`, `upgrade`, `finalize`, `program-info`, `program-id`, `pda`, `blind`, `transfer`, `idl`), `spel.toml`, exit codes and value formats
- [**IDL Format**](idl.md) — IDL v2: messages, state, events and types, and how they are generated from a core crate
- [**Client Code Generation**](client-gen.md) — *parked*: `spel-client-gen` reads v1 IDLs and is excluded from the workspace until it is ported to actor programs
