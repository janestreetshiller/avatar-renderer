# Avatar Renderer

Deterministic audio-clock facial animation, rewritten in Rust and released
under the MIT license.

One validated speech-control timeline plus one isolated character package
become per-frame normalized rig controls that any render backend can consume:

- **`crates/avatar-core`** — the backend-neutral smooth animation engine:
  timing, coarticulation, categorical bilabial closure, independent eye
  performance (fixations, drift, micro-saccades, asymmetric blinks), and
  restrained head motion, all sampled from absolute time so any frame can be
  requested in any order and always produces the same controls.
- **`crates/avatar-pipeline`** — the offline proof pipeline: control export,
  deterministic RGBA portrait sequences from registered expression atlases,
  the private-asset guard, eye-control back-tests, and cryptographically
  bound dual-style proof validation and packaging.
- **`crates/avatar-cli`** — one `avatar` command line over all of it.
- **`crates/avatar-viewer`** — the real-time GPU renderer window: the same
  engine controls driving a procedural head at the presentation rate, in the
  shell styling of the author's other GPUI applications (one retained native
  window, 46 pt header over an 8 pt-inset body, 28 pt control seats, pinned
  brand accents, hairline edges).

## Quick start

```sh
cargo build --release --locked
cargo run -p avatar-cli -- render        # embedded demo, opens the live window
```

Play a narration timeline in the real-time window against the bundled
`example` character package:

```sh
cargo run -p avatar-cli -- render \
  --timeline path/to/timeline.json \
  --characters-root characters \
  --character example
```

Export the backend-neutral control document (what a Blender render job or
your own GPU backend consumes):

```sh
cargo run -p avatar-cli -- controls \
  --timeline path/to/timeline.json \
  --output path/to/controls.json
```

Other subcommands: `sequence` (offline RGBA portrait sequence),
`guard` (private-asset policy), `validate-eyes`, `validate-proof`, and
`package-proof`. Every command fails closed on hash or contract mismatches.

Keys in the viewer: `space` pause/resume, `r` restart, `ctrl-q` quit.

## Character packages

`characters/<character-id>/` is the unit of character ownership. A package
contains public registration, rig, and animation metadata only; private media
(audio, portrait atlases, source recordings) is named by character-scoped
opaque asset IDs (`charasset:<id>:<token>`) and resolved by a local,
machine-private asset manifest. The loader rejects private paths, committed
source hashes, symlinks that escape the package, and cross-character asset
references.

The bundled `example` character is fully public and drives every test and the
viewer demo. Bring your own character by copying its shape and replacing the
tuning; no code changes are needed.

## Privacy contract

The pipeline is built so private source media never enters the repository:

- raw media extensions, local/private/output roots, and unbound `.blend`
  binaries are refused by `avatar guard`;
- every render binds its inputs by SHA-256 to an asset manifest that lives
  outside the checkout;
- proof validation verifies encoded audio packet identity or canonical decoded
  PCM identity, media geometry, black-frame absence, and A/V alignment.

See `docs/architecture.md` for the full flow and `docs/local-assets.md` for
the manifest shape.

## Building

Rust 1.90+ (edition 2024). Linux and macOS are the supported targets. Build
with the committed lockfile for reproducible dependency resolution:

```sh
cargo build --release --locked
cargo test --workspace --locked
```

On Linux the window needs a Wayland or X11 session; headless proof commands
need `ffmpeg`/`ffprobe` on the path. A patched `xattr` crate is vendored
under `vendor/` (see `THIRD-PARTY-NOTICES.md`) because gpui's HTTP client
still references an errno alias that newer `libc` releases removed.

## License

MIT — see `LICENSE`. Third-party components are listed in
`THIRD-PARTY-NOTICES.md`.
