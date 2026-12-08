# stargate-contracts

The on-chain layer of **Stargate**, a non-custodial USDC payment processor on Stellar. Merchants issue invoices, payers settle them from their own wallets, and Stargate never holds a key that can move customer funds.

This repo holds the Soroban smart contracts for the three facts that should not depend on trusting Stargate's own database: whether a payer may pay, whether an invoice was paid, and whether a settlement was properly approved.

| Repo | Role |
| --- | --- |
| **stargate-contracts** (this repo) | Soroban contracts: compliance oracle, invoice escrow, 2-of-3 treasury |
| [stargate-backend](https://github.com/StarGate-xyz/stargate-backend) | NestJS API and Rust reconciler that reads the Stellar ledger |
| [stargate-frontend](https://github.com/StarGate-xyz/stargate-frontend) | Merchant dashboard, hosted checkout, embeddable widget |

## Status

Early and built in the open. What exists today, and what does not:

| Contract | State |
| --- | --- |
| `compliance`: allow/block oracle | **Built, tested, deployed to testnet** |
| `invoice`: escrow state machine | Not started |
| `treasury`: 2-of-3 settlement | Not started |

**Live on testnet:** compliance contract [`CDL7YB6VKSUX6IAIE2EXIBUIFZIVXEGWEBYZZ62IHPUHPNFAWFM4TOX2`](https://stellar.expert/explorer/testnet/contract/CDL7YB6VKSUX6IAIE2EXIBUIFZIVXEGWEBYZZ62IHPUHPNFAWFM4TOX2)

## Stellar features used

- **Soroban smart contracts** (`soroban-sdk` 27, `#![no_std]`), built for `wasm32v1-none`
- **Contract constructors** (`__constructor`): the admin is set atomically at deploy, so nobody can initialise the contract first
- **Typed contract errors** (`#[contracterror]`, explicit `u32` codes) and **typed events** (`#[contractevent]`) on every state change, so off-chain indexers can follow along
- **Persistent storage with TTL extension**, so allow/block entries don't expire silently
- **`Address::require_auth`** for every admin action
- **Muxed accounts (`M…`)** and **USDC on Stellar** are used by the backend: one muxed address per invoice, so payments identify themselves without memos

## Compliance contract

The backend calls `is_allowed(payer)` **before** it builds any transaction for a payer. A blocked address never gets a transaction to sign.

| Function | Who | Notes |
| --- | --- | --- |
| `is_allowed(address) -> bool` | anyone | `true` only if explicitly allowed (permanently, or until a future timestamp) **and** not blocked |
| `status(address) -> AddressStatus` | anyone | `Unknown`, `Allowed`, `AllowedUntil(ts)` or `Blocked` |
| `allow_address(address)` | admin | Permanent allow. Does not lift a block |
| `allow_address_until(address, ts)` | admin | Allow until a ledger timestamp. `ts` must be in the future |
| `block_address(address)` | admin | Always wins over any allow |
| `clear_address(address)` | admin | Removes every entry for the address |
| `transfer_admin(new)` / `accept_admin()` | admin / new admin | Two-step handover. Accepting works while paused, so a key can be rotated during an incident |
| `pause()` / `unpause()` | admin | All mutations are rejected while paused. Reads still work |

Error codes: `1 Paused`, `2 NoPendingAdmin`, `3 ExpiryNotInFuture`, `4 AlreadyPaused`, `5 NotPaused`.

The full interface the backend builds against is committed in [`abis/compliance.json`](abis/compliance.json). CI fails if the code and that file disagree.

## Run it locally

You need Rust (the version is pinned in `rust-toolchain.toml` and installed automatically by `rustup`) and [stellar-cli](https://developers.stellar.org/docs/tools/cli) 27.x.

```bash
make check      # fmt check, clippy -D warnings, tests
make build      # stellar contract build -> target/wasm32v1-none/release/*.wasm
make check-abi-snapshots
```

## Try the testnet contract

```bash
stellar contract invoke --network testnet --source-account <your-testnet-key> \
  --id CDL7YB6VKSUX6IAIE2EXIBUIFZIVXEGWEBYZZ62IHPUHPNFAWFM4TOX2 \
  -- is_allowed --address <any-G-address>
```

## Deploy your own (testnet)

```bash
stellar keys generate me --network testnet --fund
make build
stellar contract deploy --network testnet --source-account me \
  --wasm target/wasm32v1-none/release/stargate_compliance.wasm \
  -- --admin $(stellar keys address me)
```

Deployed IDs go in `artifacts/addresses.json` (gitignored; see `artifacts/addresses.example.json`). The backend reads contract IDs from environment variables and never hardcodes them, so testnet and mainnet run the same code.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem, see [SECURITY.md](SECURITY.md). Don't open a public issue for it.

## License

[MIT](LICENSE)
