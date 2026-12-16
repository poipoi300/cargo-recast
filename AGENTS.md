# Cargo Recast

## What makes Recast special?

The application owns its data. A development build can select new functions
without replacing the running process. A normal Cargo build is independent
of Recast.

## A small glossary

A **host** is the frozen application. A **revision** is one group of edits.
A **snapshot** describes the functions that will run after activation.

## The ways to hurt yourself

- Never weaken gates or narrow their scope to make a change pass.
- Keep the app's working files and ordinary Cargo artifacts intact.
- A failed candidate must leave the last accepted snapshot usable.
- Never pass Rust data across independent builds of its type. Do not unload
  code that a callback, trait object or active stack might still need.
- Test with local fixtures. Never run untrusted projects.

## Commands

| Task | Command |
| --- | --- |
| Build, install and use | [README](README.md) |
| All commit gates | `uv run --locked pre-commit run --all-files` |
| All push gates | `uv run --locked pre-commit run --all-files --hook-stage pre-push` |
| Individual gates | Run the corresponding `argv` in [the registry](forge.project.toml) |

## Where code lives

- `crates/recast-core` transforms Rust source. It has no filesystem access.
- `crates/cargo-recast` owns Cargo integration, source events and the host.
- `crates/recast-state` is an independent optional library for views.
- `tools/contracts.py` checks crate boundaries and gate registration.

## Working rules from forge

- [A note from the maintainer](https://github.com/poipoi300/forge/blob/1f1ed04c45f5e061525730bb9451f56674141169/AGENTS.md#a-note-from-the-maintainer)
- [Verifying](https://github.com/poipoi300/forge/blob/1f1ed04c45f5e061525730bb9451f56674141169/AGENTS.md#verifying)
- [Commits](https://github.com/poipoi300/forge/blob/1f1ed04c45f5e061525730bb9451f56674141169/AGENTS.md#commits)
- [Taste](https://github.com/poipoi300/forge/blob/1f1ed04c45f5e061525730bb9451f56674141169/AGENTS.md#taste)
