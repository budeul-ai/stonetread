# Contributing to StoneTread

Use [Issues](https://github.com/budeul-ai/stonetread/issues) for questions, bugs and proposals.
English and Korean are welcome. For a security concern, [report it privately](SECURITY.md).

## Make a change

1. Find the closest implementation and test in the [change guide](docs/development/change-guide.md).
   For a bug, add a failing case there first. For a new API, show the call you want to write and why the existing one falls short.
2. Run `./scripts/check fast` and the [checks for the affected area](docs/development/testing.md).
   Use a dedicated MySQL instance for storage and recovery tests. Report any ignored or skipped cases.
3. Open a pull request explaining the user-visible change and the evidence. Update the relevant example,
   Python types and Rust/Python parity tests when the public API changes.

Use the toolchain in `rust-toolchain.toml`. Python changes need uv and CPython 3.14+.
For docs, run `pnpm -C docs install --frozen-lockfile` followed by `pnpm -C docs build`.

## Review

Maintainers label reproducible issues as bugs and use cases as enhancements.
Small, self-contained tasks can be marked `good first issue`. A maintainer checks the
failure case, tests and [0.1.x compatibility](docs/development/release.md) before merging.

Please follow the [code of conduct](CODE_OF_CONDUCT.md). Contributions are licensed under [Apache-2.0](LICENSE).
