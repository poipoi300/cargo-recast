<!-- cargo-recast -->
## Live Rust development

- Run `cargo recast status --json` and `cargo recast check --json` from
  your checkout before merging. These commands reuse the running host.
  A rejected candidate leaves the live version in place. Report the
  attempted revision, error and suggested correction. Retry a busy check
  after activation finishes.
- Keep state in the host and update behavior in small named functions.
  Keep field IDs stable. Supply a migration or fallback when removing
  state. Removed pages fall back to the closest surviving parent when
  the app uses Recast's navigation helper.
- Use `cargo recast preview` for an isolated process. Add `--from-live`
  only if the app offers a checkpoint. Add `--timeout-ms 5000` before
  `--` to bound a persistent preview. Discard test state after the run.
- Do not start a second watcher or restart the live app on a failed
  check. Report a rebuild boundary to the session owner. Keep running
  the project's required tests before delivery.
<!-- /cargo-recast -->
