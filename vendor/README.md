# Changed libraries

What is here changes libraries of others until the change is part of one of their releases. Copies of their code keep
their own license.

- `accesskit_windows` is [version 0.35.3](https://crates.io/crates/accesskit_windows/0.35.3), without its tests. In
  `src/node.rs` a program that fills in a field with half a character no longer ends the app.
- `pulseaudio` is [version 0.3.2](https://crates.io/crates/pulseaudio/0.3.2), without its examples and tests. In
  `src/client/reactor.rs` it no longer clears a megabyte of memory before every read, which took a fifth of a processor
  core during a call, and it goes on when a signal interrupts it.
- `rav1d` is only one file, which [version 1.1.0](https://crates.io/crates/rav1d/1.1.0) was published without. Its
  assembler code for ARM doesn't build without it. The numbers in it are the places of the fields in two of rav1d's
  structs, so they have to be looked at again with a new version. `.cargo/config.toml` tells the C compiler where it is.
