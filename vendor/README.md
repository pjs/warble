# Changed libraries

What is here comes from someone else and keeps its own license. Warble uses these copies until the change is part of a
release of the original.

- `pulseaudio` is [version 0.3.2](https://crates.io/crates/pulseaudio/0.3.2), without its examples and tests. In
  `src/client/reactor.rs` it no longer clears a megabyte of memory before every read, which took a fifth of a processor
  core during a call, and it goes on when a signal interrupts it.
