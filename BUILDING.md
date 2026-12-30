# Building it yourself

You need Rust 1.98.1 (`rustup` takes the right one from `rust-toolchain.toml`) and Visual Studio's C++ build tools. The libraries are in `vendor`; nothing is
fetched while it builds.

```
cargo build --release --locked --offline -p hustler-game -p hustler-shadermaker
```

Then put `hustler.exe`, `hustler_game.dll` and `shadermaker.exe` from `target\release` into the folder `bin` of the port, and start its `PLAY.cmd`.

`docs/PC_RENDER.md` and `docs/PC_SYSTEM.md` say how it works. The cache's test of the earlier layer and the parts nothing here uses were left out of this copy.
