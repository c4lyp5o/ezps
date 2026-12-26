# AGENTS.md

Guidance for AI coding agents working on ezps, one of the ez* apps. Humans:
[DEVELOPER.md](DEVELOPER.md) has the same commands with more context.

## Ground rules

1. **No commits, pushes, PRs, tags, releases or deploys without the owner's explicit OK.** Patch, test, report.
2. **Never print, log or commit secrets.** No keys, passwords or tokens in code, fixtures, logs or commit messages.
3. **Never report a check as passing unless you ran it.** Quote the real output; a skipped check is not a pass.
4. **Never commit a game, a BIOS**, or a picture, sound or save state made from one. Tests build their own tiny discs and programs.
5. **Prove a regression test catches the bug.** Undo the fix, watch the test fail, restore it.

## Branches and releases

- `development` is the integration branch; `master` is released code. Branch from `development` (`feat/…`, `fix/…`, `chore/…`). There is no `main`, `dev` or `staging`.
- Conventional Commits (`fix(gpu): …`) with a body that says why. User-visible changes get a line under `## [Unreleased]` in `CHANGELOG.md`.
- Release (only with the owner's OK): the steps in [DEVELOPER.md](DEVELOPER.md#release). The version lives in `Cargo.toml`.

## This repo

- Rust, edition 2024. `src/` is one crate (library and `ezps` program), modules per hardware block; only `bus` connects them. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has the contracts and the decisions behind them; change it with the code.
- The gate, before every commit:

  ```bash
  cargo test && cargo test --features window
  cargo clippy --all-targets -- -D warnings && cargo clippy --all-targets --features window -- -D warnings
  (cd android && cargo test && cargo clippy --all-targets -- -D warnings && cargo clippy --target aarch64-linux-android -- -D warnings)
  ```

- The default build is headless with no GUI dependencies; the window is behind `--features window`. Keep it that way.
- The kernel (`src/kernel`) is ezps's own work. Never copy code or tables out of a BIOS. All of its state lives in the console's memory, so save states need nothing extra.
- Anything that changes what a program can see must raise `effects` in `bus.rs`, or the idle skip in `cpu.rs` will jump over it. A speed change must leave end states byte-identical with the old build.
- The front ends (command line, window, Android) talk to `Console` (`src/console.rs`).
- `android/` is its own Cargo workspace. `android/src/app.rs` has no Android in it, so test there.
- Loading a save state must never undo what the game saved to the memory card.
- Acceleration (`accel`, `hard`): software drawing is the reference. Run its tests with `EZPS_NEED_GL=1`, or a computer without OpenGL passes them over. The owner decided against Vulkan and a 1x setting.
- Files: `cards`, `states`, `screens` and `cheats` in `%LOCALAPPDATA%\ezps` or `~/.config/ezps`, never next to the game.
- Speed claims come from `cargo run --release --example bench`; compare with the old build side by side.
- The app is named `ezps`, lowercase, in UI and docs. `ezps2` is another project.
- Docs follow the ez writing style: talk to "you", task-titled sections, numbered steps that start with a verb, "You should see …", troubleshooting as a table. `README.md` is for players; build, internals and measurements go in `DEVELOPER.md`.
