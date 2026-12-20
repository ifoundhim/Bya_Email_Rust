# Contributing to Bya Mail

Thanks for helping make Bya Mail faster, lighter and safer. Bug reports, ideas, documentation fixes and code are all welcome.

## Where to ask or report

- **Bug:** open an [issue](https://github.com/ifoundhim/Bya_Email_Rust/issues/new/choose) using the bug report form.
- **Question, setup help or general idea:** use [Discussions](https://github.com/ifoundhim/Bya_Email_Rust/discussions).
- **Feature request:** open an issue with the feature request form. Short, concrete proposals are welcome.
- **Security vulnerability:** do **not** open a public issue. Follow [SECURITY.md](SECURITY.md) and use a private GitHub advisory.

Please never post passwords, OAuth tokens, private email addresses or raw mailbox contents. Redact logs and screenshots first. GitHub sends issue and discussion updates to your GitHub notification email; make sure the repository is set to **Watching → All Activity** (or **Participating**) if you want the replies by email.

## Development setup

Requirements: Rust with the pinned toolchain in `rust-toolchain.toml`, plus the platform libraries for GPUI and keyring. The full list is in [README.md](README.md#build--test) and `.github/workflows/release.yml`.

```sh
cargo build --release
cargo test --workspace
```

Build the macOS app bundle with:

```sh
./scripts/build-app.sh
```

Use a throw-away profile when testing (`--profile DIR` or `BYA_HOME`) instead of your real `~/.bya`. Keep any test account credentials in environment variables or the OS keychain; never commit `.env` files or profiles.

## Pull requests

1. Describe what the change does and why; link the related issue if there is one.
2. Keep changes focused, with tests for behaviour changes where practical.
3. Run `cargo test --workspace` before opening the PR.
4. Keep the MPL-2.0 file header on new Rust source files and follow the style of the surrounding crate.
5. Do not add real personal data, credentials, or third-party code whose licence is incompatible with MPL-2.0. See [NOTICE](NOTICE) and `deny.toml`.

By contributing, you agree that your contribution is licensed under the Mozilla Public License 2.0 (MPL-2.0), the same licence as the rest of the project.
