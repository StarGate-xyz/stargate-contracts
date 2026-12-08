default:
    @just --list

fmt:
    cargo fmt --all

lint:
    cargo clippy --all-targets -- -D warnings

test:
    cargo test

check: fmt lint test

build:
    stellar contract build

abi:
    LC_ALL=C LANG=C bash scripts/gen_abi.sh
