# Contributing

How to send a change to Nyxov. How it works inside: [docs/TECH.md](docs/TECH.md) (short) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) (long).

## Build

[docs/BUILD.md](docs/BUILD.md) lists the system packages and the build commands. `rust-toolchain.toml` pins Rust 1.100.0. Release builds use the bundled FFmpeg through `tools/build-linux.sh`.

## Pull requests

- One change per pull request.
- Run these checks before you push:

  ```sh
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```

- Fix all clippy warnings.
- Write docs and comments in short, active sentences.
- Update `docs/ARCHITECTURE.md` in the same pull request when you change the structure.

## Dependencies

- Do not add one without a reason in the pull request.
- Use `jiff` for dates and times, not `chrono`.
- When you add or update one, regenerate the licence file:

  ```sh
  cargo install --locked cargo-about --features cli
  cargo about generate --locked about.hbs -o THIRD-PARTY-LICENSES.txt
  ```

  A licence outside `about.toml` fails on purpose. Ask in the pull request first.

## Tests

The normal tests need no GPU. The hardware tests are ignored by default. Run them with:

```sh
cargo test -p nyxov-encode --test hardware -- --ignored
```

`tools/desktop-test.sh` tests the release daemon on a real desktop. It plays YouTube videos full screen in your Firefox, saves a clip and shrinks it to 20, 50 and 500 MB. The results and the daemon's CPU, memory and GPU load go to a new `/tmp/nyxov-desk.*` folder. The first run asks for the screen in the portal dialog.

## Performance

Read [docs/OPTIMIZATIONS.md](docs/OPTIMIZATIONS.md) first. It lists what we optimized, what we dropped, the open ideas and what a good report holds. Ideas and reports are welcome.

A performance change needs a number from an A/B run, see [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

## GPU profiles

Add or change a file in `profiles/gpus/`.

- It must match `profiles/gpus/schema.json`, and the test `all_profiles_parse` must pass.
- The main match uses vendor and generation. Use PCI IDs only for overrides and quirks.

Copy this template into the pull request:

```markdown
### GPU
- Model:
- Vendor and generation:
- PCI ID (`lspci -nn`):
- Driver and version:

### Change
- File:
- Fields changed and why:

### Evidence
- Encoder used (NVENC or VA-API):
- Codec and resolution tested:
- Test length and result:
- Frame-time impact in game (if known):
- Logs or `ffprobe` output:
```
