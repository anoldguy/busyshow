# busybar-anim

Encoder and decoder for the [BUSY Bar](https://busy.app/) `.anim` animation container, with conversion from GIF, animated WebP and APNG. The container format is described in `lib/anim_file/anim_file_format.h` of the [firmware](https://github.com/busy-app/busybar-firmware).

Version 0.3 and later read and write `bicycle1`, the format that firmware 1.3 and newer play. For older firmware, use 0.2, which reads and writes `bicycle0`.

For the Rust docs, see [docs.rs](https://docs.rs/busybar-anim). Add to your crate by running `cargo add busybar-anim` or adding `busybar-anim` to your dependencies, e.g.

```toml
[dependencies]
busybar-anim = "0.3.0" # check latest version https://crates.io/crates/busybar-anim
```

# License

Licensed under either of

* Apache License, Version 2.0, ([LICENSE-APACHE](../../LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
* MIT license ([LICENSE-MIT](../../LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## Contribution

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
