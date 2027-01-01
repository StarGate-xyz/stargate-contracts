# stargate-contracts

The on-chain layer of **Stargate**. It is for independent tutors: a student locks the full fee for a course before the first lesson, and the [`lock` contract](#payment-lock) decides when the money may leave. No key, including ours, can move it any other way. To try the whole product, see the [one-command demo](https://github.com/StarGate-xyz/stargate-backend#try-it-one-command).

The contracts hold the facts that should not depend on trusting Stargate's own database: whether a job's money is locked and who it belongs to, whether a payer may pay, and whether an invoice was paid.

| Repo | Role |
| --- | --- |
| **stargate-contracts** (this repo) | Soroban contracts: payment lock, compliance oracle, invoice record |
| [stargate-backend](https://github.com/StarGate-xyz/stargate-backend) | NestJS API and Rust reconciler that reads the Stellar ledger |
| [stargate-frontend](https://github.com/StarGate-xyz/stargate-frontend) | Web app for tutors and students |

## Status

Early and built in the open. What exists today, and what does not:

| Contract | State |
| --- | --- |
| `compliance`: allow/block oracle | **Built, tested, deployed to testnet** |
| `invoice`: invoice lifecycle record | **Built, tested, deployed to testnet** |
| `lock`: holds a student's fee until the lessons are settled | **Built, tested, deployed to testnet. Unaudited: no real money** |
| `treasury`: 2-of-3 settlement | Not started |

**Live on testnet:**

| Contract | ID |
| --- | --- |
| compliance | [`CDL7YB6VKSUX6IAIE2EXIBUIFZIVXEGWEBYZZ62IHPUHPNFAWFM4TOX2`](https://stellar.expert/explorer/testnet/contract/CDL7YB6VKSUX6IAIE2EXIBUIFZIVXEGWEBYZZ62IHPUHPNFAWFM4TOX2) |
| invoice | [`CDR3OLK2N5L2M4QV2VAV7AZ6CBGURVUAEY4XPL46XOSRX2ZBRUSWIP4T`](https://stellar.expert/explorer/testnet/contract/CDR3OLK2N5L2M4QV2VAV7AZ6CBGURVUAEY4XPL46XOSRX2ZBRUSWIP4T) |
| lock (at most 1,000 USDC per lock) | [`CCO2IEA63JKH5RN6FUWK7VOEHJSEEEAVASA7DU2D66X2DYMMIAA3CG32`](https://stellar.expert/explorer/testnet/contract/CCO2IEA63JKH5RN6FUWK7VOEHJSEEEAVASA7DU2D66X2DYMMIAA3CG32) |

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

## Invoice contract

The on-chain record of each invoice's lifecycle. **It holds no funds.** The payer pays the merchant's muxed address directly. The admin is the reconciler's key: it records each invoice when the API creates it, and attests payment once it has matched the payment on the ledger. Anyone can then check whether an invoice was paid, by which transaction and when, without trusting Stargate's database.

Lifecycle: `Pending` → `Paid` | `Cancelled` | `Expired`. All three end states are final, and invoice ids can't be reused.

| Function | Who | Notes |
| --- | --- | --- |
| `create_invoice(id, merchant, amount, expires_at)` | admin | `id` is the API's UUID as 16 bytes. `amount` is in stroops (1 USDC = 10,000,000) and must be > 0. `expires_at` must be in the future |
| `mark_paid(id, tx_hash, amount_paid)` | admin | Only from `Pending`. `amount_paid` must equal `amount` exactly. Accepted until `expires_at + grace window` |
| `cancel_invoice(id)` | admin | Only from `Pending` |
| `batch_expire(ids) -> u32` | **anyone** | Expires listed invoices that are pending and past their grace window. Ids that don't qualify are skipped. At most 50 per call |
| `get_invoice(id)` / `get_invoice_status(id)` | anyone | |
| `set_grace_window(secs)` / `get_grace_window()` | admin / anyone | Capped at 3600 s. Covers payments that land just before expiry but are confirmed just after |
| `transfer_admin` / `accept_admin` / `pause` / `unpause` | admin | Same rules as the compliance contract |

Error codes: `1 Paused`, `2 NoPendingAdmin`, `3 AlreadyPaused`, `4 NotPaused`, `5 InvalidAmount`, `6 ExpiryNotInFuture`, `7 InvoiceExists`, `8 InvoiceNotFound`, `9 NotPending`, `10 InvoiceExpired`, `11 AmountMismatch`, `12 GraceWindowTooLong`, `13 ExpiryOverflow`, `14 BatchTooLarge`.

## ABI snapshots

The full interface the backend builds against is committed in [`abis/`](abis/). CI fails if the code and those files disagree.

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

## Payment lock

In the contract, `freelancer` is the tutor, `client` is the student or whoever pays, and a delivery is the tutor saying the lessons are finished. The names come from the first version. They are part of the deployed contract and of each lock's key, so they stay.

The client locks the full price before any lesson. The money can then leave the contract only like this:

| State | Who can act | Result |
|---|---|---|
| Any open state | client: `approve(key)` | all to the freelancer |
| Any open state | freelancer: `refund(key)` | all to the client |
| Locked | freelancer: `deliver(key)`, before `deliver_by` | starts the review period |
| Locked | client: `reclaim(key)`, from `deliver_by` | all to the client |
| Delivered | client: `dispute(key)`, before the review ends | stops the clock |
| Delivered | **anyone**: `claim(key)`, once the review has ended | all to the freelancer |
| Disputed | referee: `resolve(key, to_freelancer)`, within 30 days | split as decided |
| Disputed | **anyone**: `split(key)`, after 30 days | split in half |
| Settled | **anyone**: `withdraw(key)` | pays a share that couldn't be delivered earlier |
| Settled | its owner: `withdraw_to(key, owner, to)` | sends their own unpaid share to another address |

`lock(client, terms)` is signed by the client. `terms` is everything both sides agreed: a job id, the freelancer, the referee, the amount, the time to deliver (1 to 60 days) and the time to review (3 to 14 days).

A lock is stored under `key(terms)`, the SHA-256 of those terms. If you work out the key from what you agreed and find a lock there, exactly those terms are locked. Nobody can block a key or fake a lock without locking the full price for that freelancer.

**There is no admin, pause or upgrade.** Nobody can freeze, move or redirect a locked payment, including whoever deployed the contract. The cost is that a bug can't be patched in place, so each lock is capped at the `max_amount` set at deployment.

Things to know before building on it:

- The cap is per lock. The total held by the contract isn't capped.
- The client must hear about a delivery. Silence for the whole review period pays the freelancer, even if the lessons never happened.
- The referee decides disputes alone, and nobody checks that they agreed to do it. If they stay silent, the money is split in half, which helps whichever side has the weaker case. Choose a referee who will act.
- **Add a margin to the simulated write limit** (1 KB is plenty). If the side being paid can't receive USDC, its share is kept for `withdraw`. The simulation then leaves the contract's own balance entry out of its estimate, and without a margin the network refuses the call. `scripts/live-testnet.mjs` shows how.
- `scripts/live-testnet.mjs` runs all of this with real testnet USDC.

## Deploy your own (testnet)

```bash
stellar keys generate me --network testnet --fund
make build
stellar contract deploy --network testnet --source-account me \
  --wasm target/wasm32v1-none/release/stargate_compliance.wasm \
  -- --admin $(stellar keys address me)
stellar contract deploy --network testnet --source-account me \
  --wasm target/wasm32v1-none/release/stargate_invoice.wasm \
  -- --admin $(stellar keys address me) --grace_window_secs 60
```

Deployed IDs go in `artifacts/addresses.json` (gitignored; see `artifacts/addresses.example.json`). The backend reads contract IDs from environment variables and never hardcodes them, so testnet and mainnet run the same code.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem, see [SECURITY.md](SECURITY.md). Don't open a public issue for it.

## License

[MIT](LICENSE)
