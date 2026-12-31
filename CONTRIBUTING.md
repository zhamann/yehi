# Contributing

Thanks for helping. yehi is a renderer and stays one: a JSON spec goes in, a video comes out. Changes that make it faster, more correct, more portable, or clearer to drive are welcome; editing features and UI are out of scope.

## Build and test

You need [rustup](https://rustup.rs), which installs the compiler `rust-toolchain.toml` pins, [ffmpeg](https://ffmpeg.org), [cargo-deny](https://github.com/EmbarkStudios/cargo-deny) (`cargo install --locked cargo-deny`) and [shellcheck](https://www.shellcheck.net). The end-to-end tests render on the GPU, or on the CPU through a software Vulkan driver on Linux (`apt install mesa-vulkan-drivers`).

```bash
bin/verify                              # the checks CI runs on Linux: fmt, clippy, tests, the oldest supported Rust, cargo deny, shellcheck
cargo build --release && ./target/release/yehi video examples/hello.json -o x.mp4 --benchmark
```

`--benchmark` renders without encoding, to time rendering alone.

`bin/verify` stops at the first failing check and ends with a summary. Run `git config core.hooksPath .githooks` once to check formatting on commit and run `bin/verify` on push.

## Rules

[AGENTS.md](AGENTS.md) has the layout and the rules every change follows. Speed is the feature: measure before and after any change on the hot path, and say what you measured in the pull request.

## Releasing

Maintainers: set `version` in `Cargo.toml`, run `cargo build` so `Cargo.lock` follows, and merge that change as `chore: release X.Y.Z`.

When it lands on `main`, the release workflow runs the CI checks, builds the binary for each platform (Linux ones against glibc 2.17), and publishes the crate to crates.io, then `yehi-<platform>` and the launcher, `@zhamann/yehi`, to npm. Last, it creates the `vX.Y.Z` tag and a GitHub release with the binaries, their licenses, and `SHA256SUMS`. A prerelease version like `0.2.0-rc.1` publishes under npm's `next` tag, so `latest` stays on the newest stable release.

Publishing uses trusted publishing on both [crates.io](https://crates.io/docs/trusted-publishing) and [npm](https://docs.npmjs.com/trusted-publishers), so no token is stored. The crate and each npm package trust this repository's `release.yml` in the `release` environment, which runs only from `main`. A failed release can be re-run, or fixed by a change to `release.yml`, which starts it again. Versions already published are skipped.
