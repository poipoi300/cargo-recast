<!-- cargo-recast -->
## Live Rust development

- Check `cargo recast status --json` before editing. One owner runs
  `cargo recast --locked -p PACKAGE --bin NAME --follow main` from the
  clean local branch being tested. Substitute the project's actual names.
  Omit `-p PACKAGE` when the workspace selects the right package unambiguously.
- Edit named function and ordinary method bodies, including concrete
  trait implementations on local types. Add free helpers in existing
  modules. Pass state as an argument. New methods need a fresh
  name on a local non-generic type. Prefer full paths or function-local
  `use`. Keep host types, signatures and module boundaries stable.
- Keep state in the host and update behavior in small named functions.
  Keep field IDs stable and document defaults on accessors. Supply a
  migration or fallback for changed types and removed pages.
- Run `cargo recast check --json` in your worktree before handoff and
  again if main advances. Read the result even on failure. Correct the
  reported source or retry after an activation. Report the attempted and
  running revisions, error and suggestion if blocked.
- When safe, exercise the change with
  `cargo recast preview --timeout-ms 5000 -- ARGS`. Add `--from-live`
  before `--` if the app offers a checkpoint. Investigate any field reset
  warning before merging. Redirect saves via `Session::preview_dir()?`
  and isolate external effects. The preview shares the filesystem.
- Do not start a second watcher or restart the live app on a failed
  check. Report a rebuild boundary to the session owner. Keep running
  the project's required tests before delivery.
<!-- /cargo-recast -->
