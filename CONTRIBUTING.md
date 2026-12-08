# Contributing to stargate-contracts

## Claiming an issue

1. Pick an open issue that has no assignee. Issues labelled `good first issue` don't need knowledge of the whole system.
2. Comment on it saying you'd like to take it. A maintainer will assign you, usually within 48 hours.
3. If you go a week with no update, the issue may be reassigned. Say so if you need more time.

Every issue lists the problem, the scope, **done when** checks and what is out of scope. If something is unclear, ask on the issue before you start.

## Making a change

1. Fork, then branch from `main`.
2. Keep each pull request to a single issue, and link it (`Closes #N`).
3. Use [Conventional Commits](https://www.conventionalcommits.org/): `feat(compliance): …`, `fix(invoice): …`, `test: …`, `docs: …`.

## Checks that must pass

CI runs these on every pull request. Run them locally first:

```bash
make check                 # cargo fmt --check, clippy -D warnings, cargo test
make build                 # wasm builds with stellar-cli 27.x
make check-abi-snapshots   # abis/ matches the code
```

If you change a contract's public interface, run `make update-abi-snapshots` and commit the updated `abis/*.json`. The backend builds against those files.

## Contract rules

These hold for every contract. A pull request that breaks one won't be merged, even if CI is green.

- Every mutating entry point checks auth, is rejected while paused, and returns a typed `#[contracterror]`. No `panic!` or `unwrap` on input the caller controls.
- Every state change emits an event.
- Money is `i128` in stroops (1 USDC = 10,000,000). Use checked arithmetic.
- No hardcoded addresses or contract IDs.
- Every new behaviour comes with a test, including at least one failure path.

## Security

Don't open public issues for vulnerabilities. See [SECURITY.md](SECURITY.md).
