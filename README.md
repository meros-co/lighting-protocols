# lighting-protocols

Rust implementations of the public standards lighting, sound and video use to
talk to each other, each a crate of its own with no dependencies beyond `std`
(and `serde` for timecode):

| Crate | Standard |
|---|---|
| `meros-sacn` | ANSI E1.31 (sACN): streaming DMX over IP — send, receive, sync and universe discovery |
| `meros-artnet` | Art-Net 4: DMX, sync, polling and node discovery, RDM over Art-Net, timecode and triggers |
| `meros-rdm` | ANSI E1.20 (RDM): packets, discovery, parameters, a controller and a simulated responder |
| `meros-timecode` | SMPTE ST 12-1 timecode at eleven rates, LTC encode and decode, MIDI Time Code, MIDI Machine Control and MIDI clock |

Use a crate as a git dependency, pinned by your `Cargo.lock`:

```toml
[dependencies]
meros-sacn = { git = "https://github.com/meros-co/lighting-protocols" }
```

## Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

MIT. See [LICENSE](LICENSE).
