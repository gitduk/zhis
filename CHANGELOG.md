# Changelog

## 0.9.0 - 2026-12-31

### Breaking Changes

- `zhis` is now developed independently of `overflowy/zhist` and no longer promises byte-for-byte CLI or shared-file compatibility (existing `history.jsonl` files remain readable).
- Migrated CLI flags to standard POSIX/GNU conventions via `clap`:
  - `-dir`, `-limit`, `-uniq`, `-no-arrow-binds`, `-exit`, `-ms`, `-ts`, `-pid`, `-id`, `-cols`, `-count`, `-all` are now `--dir`/`-d`, `--limit`/`-n`, `--uniq`/`-u`, `--no-arrow-binds`, `--exit`, `--ms`, `--ts`, `--pid`, `--id`, `--cols`, `--count`, `--all`.
  - `init` now accepts an optional shell argument (`zhis init [zsh]`).
  - `--id` is now required for `get`, `fit`, and `delete`.
  - `--limit` now rejects negative values (`0` means unrestricted), while `--dir`, `--id`, and `add`'s `--pid`/`--ms`/`--ts` still accept hyphen-leading values (`add --pid` warns on unusable values without dropping the entry).
  - Unexpected positional arguments are now rejected, and `--` terminates flags.
- Entry IDs and in-flight IDs now reject leading `+` signs.

### Fixed

- Fixed a panic in `zhis fit` when a command contained `ESC` (`\x1b`) followed by a multi-byte UTF-8 character.
- Fixed `zhis import` corrupting non-ASCII commands (e.g. CJK, emoji) by decoding zsh `EXTENDED_HISTORY` metafication before UTF-8 conversion.
- Fixed `zhis list --limit N --uniq` undercounting (or dropping) the `×N` repeat badge on the oldest returned row when its run crossed the window boundary, and started the initial window at `N + 1` to avoid a guaranteed wasted pass on distinct tails.
- Fixed `display_command` leaving ANSI escape parameters (e.g. `[31m`) visible in picker rows and diverging from `display_width` (added CSI/OSC handling in one shared scanner, stopping CSI scans on embedded `ESC` per ECMA-48).
- Fixed `rel_time` producing negative strings for future timestamps or overflowing on extreme imported timestamps.
- Fixed `get_at` attempting to seek past `i64::MAX` on crafted `u64` IDs instead of returning `EntryNotFound`.
- Fixed `zsh/init.zsh` to pass paths via environment variables instead of interpolating them into `fzf` `--bind` action strings, wrap temp-file lifecycle in `always` (including write and `mkdir` failures), split `HIST_EXCLUDE` on tabs as well as spaces, and ignore overflowing `ZHIS_LIST_LIMIT` values.

### Changed

- Switched file offsets, sizes, and sequence numbers in the store (including `StoredLine.i`) from `i64` to `u64` with checked sequence increments and atomic `create_new` `.seq` updates.
- Bounded `import-jsonl` line reads to the 4 MiB line limit via `Read::take`.
- Added `rust-version = "1.89"`, `[lints]` configuration in `Cargo.toml`, and a dedicated CI workflow (`.github/workflows/ci.yml`) with MSRV checking.
- Split store unit tests into `src/store/tests.rs`.
- Added `Copyright (c) 2026 gitduk` alongside the original MIT copyright notice in `LICENSE` and updated `README.md` for independent positioning and the new CLI.
- Expanded `--help` output to document `ZHIS_LIST_LIMIT` and `XDG_STATE_HOME` (`clap` emits `error:` for CLI parse errors; store/env helpers emit `zhis:`).
