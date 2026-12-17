# Third-party notices

This project is MIT-licensed (see `LICENSE`). It depends on the following
third-party components, each under its own license:

| Component | License | Notes |
| --- | --- | --- |
| `gpui` 0.2.2 (Zed Industries) | Apache-2.0 | Windowing and GPU UI framework. |
| `image`, `imageproc` | MIT OR Apache-2.0 | Offline PNG sequence rendering. |
| `serde`, `serde_json` | MIT OR Apache-2.0 | Contract documents. |
| `sha2`, `blake2` | MIT OR Apache-2.0 | Integrity hashes and seeded derivation. |
| `clap` | MIT OR Apache-2.0 | Command-line interface. |
| `rayon` | MIT OR Apache-2.0 | Parallel pixel work where useful. |
| `xattr` 0.2.3 (patched) | MIT | Transitive dependency of gpui. The patch in `vendor/xattr-0.2.3` restores the `ENOATTR` errno alias that newer `libc` releases removed on Linux; it changes nothing else. |

Runtime tools (not distributed with this project): `ffmpeg`/`ffprobe` are
invoked as external executables for proof packaging and validation; Blender is
invoked as the authoring and offline proof renderer. Their own licenses apply
to those binaries.
