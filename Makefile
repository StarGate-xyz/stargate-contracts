.PHONY: fmt lint test check build update-abi-snapshots check-abi-snapshots

fmt:
	cargo fmt --all

lint:
	cargo clippy --all-targets -- -D warnings

test:
	cargo test

check:
	cargo fmt --all --check
	cargo clippy --all-targets -- -D warnings
	cargo test

build:
	stellar contract build

update-abi-snapshots:
	LC_ALL=C LANG=C bash scripts/gen_abi.sh

check-abi-snapshots:
	LC_ALL=C LANG=C bash scripts/gen_abi.sh
	git diff --exit-code abis/
