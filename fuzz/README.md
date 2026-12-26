# Fuzz targets

Own workspace, nightly only, not part of the main build.

| Target | Reads |
|---|---|
| `frames` | peer frames |
| `events` | stored and wire events |
| `wiki` | wiki patches and the folded base |
| `mls` | group messages |
| `logo` | an image from outside, as a logo and as a preview |

```
cp Cargo.lock fuzz/    # fuzz the shipped versions
cargo +nightly fuzz run --release <target> -- -rss_limit_mb=2048 -max_total_time=1800
```

- `--release` keeps the profile in `fuzz/Cargo.toml`: debug assertions are
  on, except for `openmls`, which asserts that a received frame decrypts.
  The main workspace switches those off for the same reason.
- `corpus/` and `artifacts/` stay untracked. A crash input never enters the
  repo: write the test for the rule it breaks.
