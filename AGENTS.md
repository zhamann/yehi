# Yehi

A CLI that renders video from a JSON spec as fast as the machine allows: GPU compositing (wgpu), GPU color conversion, and the fastest ffmpeg encoder available. It's built for agents to drive. It stays a renderer: no editing features, no UI.

## Layout

- `src/spec.rs`: the JSON format, validated into the composition model. Unknown fields and fields on the wrong layer type are errors.
- `src/anim.rs`, `src/expr.rs`: animatable values (constants, expressions, keyframes) and the expression language.
- `src/scene.rs`: loading assets onto the GPU, and evaluating a frame into instances and ops.
- `src/gpu.rs`, `src/shaders/`: pipelines, the compositor, YUV/RGBA conversion, and shader-layer compilation.
- `src/text.rs`: font loading, shaping, the glyph atlas. `src/video.rs`: video-layer decoding. `src/render.rs`: drawing stills, and the loop that feeds the encoder. `src/encode.rs`: encoder choice and the ffmpeg command. `src/sheet.rs`: contact sheets.
- `docs/spec.md`: the spec reference, compiled into the binary as `yehi docs`.
- `skills/yehi/SKILL.md`: the agent skill.
- `npm/`: the npm distribution. `@zhamann/yehi` is a Node launcher that runs the binary from a `yehi-<platform>` package (npm installs only the one matching the machine); `stage.mjs` lays the packages out from built binaries, and `.github/workflows/release.yml` builds and publishes them when a new version lands on `main` (see CONTRIBUTING.md).
- `about.toml`, `about.hbs`, `scripts/third-party-licenses.sh`: the dependency license notices shipped with every binary. CI fails when a new dependency's license isn't one `about.toml` accepts. `scripts/third-party-licenses.sh <out file>` writes the notices with a checksum-verified cargo-about, and needs cargo and curl.
- `npm/stage.mjs --artifacts <dir> --out <dir> [--notices <file>] [--require-all]` lays out `yehi-<platform>/` from `<artifacts>/<platform>/yehi` and the `yehi/` launcher that depends on them; the version comes from `Cargo.toml`.
- `Cargo.toml`'s `dist` profile builds the published binaries: fat LTO makes them 6 MB instead of 8 for twice the build time, and no faster, since the GPU and the encoder set the pace.

## Rules

- **Speed is the feature.** Measure before and after any change on the hot path (`yehi video <spec> -o x.mp4 --benchmark` skips encoding to time rendering alone). Nothing per frame on the CPU should scale with pixels.
- **Every frame is a pure function of time.** No state carried between frames except decoder read-ahead; any frame must render the same alone, in any order, on any machine.
- **Errors are for agents.** Name the field path and say what's allowed.
- **The docs are the interface.** A change to the spec format updates `docs/spec.md` in the same change, and `yehi check` must catch what the docs forbid.
- **Portable.** Nothing tied to one OS or GPU; hardware encoders are chosen at run time with a software fallback.

## Commands

- `bin/verify`: the checks CI runs on Linux, in order, stopping at the first failure: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, `cargo check` on the oldest supported Rust (`rust-version` in `Cargo.toml`), `cargo deny check` (advisories, licenses matching `about.toml`, banned crates and sources, configured in `deny.toml`) and shellcheck on the shell scripts. Run it whole and unfiltered, and read all its output; it ends with a summary. It needs cargo-deny and shellcheck, and says how to install whichever is missing.
- The tests are unit tests and end-to-end tests on `examples/hello.json`, which need a GPU or Mesa's software Vulkan, and ffmpeg. CI also builds for Windows and both kinds of Mac, writes the license notices and packs the npm packages. `Check` passes a pull request whose Mac job GitHub abandoned for lack of a free Mac, but a release needs that job to pass. On `main` and in releases, `.github/workflows/retry.yml` re-runs abandoned jobs up to three times.
- `rust-toolchain.toml` pins the compiler for development, CI and releases; Dependabot bumps it. `git config core.hooksPath .githooks` turns on hooks that check formatting on commit and run `bin/verify` on push.

## Code

- Clippy runs with `pedantic` (in `Cargo.toml`'s `[lints]`) and `-D warnings`. The three cast lints are allowed crate-wide: a renderer converts between floats and pixel integers on purpose, and `TryFrom` can't express a float-to-integer conversion. For anything else, fix the code; when a lint is wrong for one item, use `#[expect(lint, reason = "...")]` on that item.
- The other lints in `Cargo.toml`, with their limits in `clippy.toml`, keep the code small and strict: every variant matched by name, no `unwrap`, `expect` or `panic!` outside tests, no discarded errors, and functions of at most 60 lines, 5 arguments, 4 levels of nesting and no `bool` parameters.
- No `unsafe` (`unsafe_code = "forbid"`).
- No comments, apart from `///` on public items (and the clap fields whose docs are `--help`) and a single-line `// WARNING:` for a hazard someone will step on again. Make the code explain itself with names, types and small functions; reasons go in the pull request.
- Tests use the real thing: real renders, real ffmpeg. `deny.toml` bans mocking crates, and `clippy.toml` bans `std::thread::sleep`.
