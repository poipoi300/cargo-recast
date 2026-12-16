# Cargo Recast

Edit a Rust function while your application is running. On the next call,
the new code sees the same world, player position, open menu and form values.
A compiler error leaves the previous revision running.

Recast is an experimental development tool for **trusted local Cargo
binaries**. It needs no annotations or new dependencies for ordinary function
edits. Normal builds keep using the original source.

## Try it

Install from Git with Rust 1.98 or later.

```sh
cargo install --locked --git https://github.com/poipoi300/cargo-recast cargo-recast
```

Run from your Cargo project. From a virtual workspace root, Recast can
select a unique binary or example. It respects Cargo's default members
and `default-run`. Inside a package it stays there. Use `-p` to resolve a
tie or to choose a different package explicitly.

```sh
cargo recast --locked
cargo recast --locked --bin my-app
cargo recast --locked -p my-app --bin my-app -- --app-argument
```

To try the included demo, start in [examples/dashboard](examples/dashboard)
and run `cargo recast --locked`. Enter `walk 9` and `volume 81`. Edit
[view.rs](examples/dashboard/src/view.rs) while the program runs.

1. Change `"Sound"` to `"Studio"`. The label changes in place.
2. Remove `"settings/audio/device",` from `pages()`. The selection moves
   up to `settings/audio`. Position 49 and volume 81 stay put.
3. Replace the title string with an undefined variable. In another terminal,
   run `cargo recast status` to find the error. Fix the edit and save again.
4. Run `cargo recast preview --from-live -- "walk 2"`. The preview shows
   position 51 and exits. Enter `walk 1` in the live app to see 50.

Enter `quit` to finish the demo. To build the tool locally instead, run
`cargo build --release --workspace --locked` in this repository and use the
`cargo-recast` executable from the release directory.

## One running app, several worktrees

Run `cargo recast init` once to append the [agent handoff](crates/cargo-recast/instructions.md)
to your project's `AGENTS.md`. This is optional. It doesn't install Git hooks.

In a clean checkout of the local branch you want to use, start one watcher.

```sh
cargo recast --locked -p my-app --bin my-app --follow main
```

The watcher reads committed source files by Git object ID, so a half-written
file in the checkout does not become a live Rust edit. It never fetches,
pulls, merges, switches branches or stages changes. When several commits
arrive during compilation it can skip superseded revisions.

Run these commands in another worktree of the same Git repository.
Use the same Recast build as the watcher. The private session format can
change between releases.

| Command | What it does |
| --- | --- |
| `cargo recast status --json` | Shows the running and attempted revisions, PID, timings, changed names and latest diagnostics. |
| `cargo recast check --json` | Compiles the candidate diff against the accepted snapshot. No Cargo build or activation. |
| `cargo recast preview` | Starts a private process with the candidate code and fresh in-memory state. |
| `cargo recast preview --from-live` | Requests an application-defined checkpoint for the private process. |
| `cargo recast preview --timeout-ms 5000` | Stops the preview if it runs longer than five seconds. Useful for a window or persistent loop. |

In follow mode, checks and previews combine edits with the accepted revision
using their common Git ancestor. Conflicts name the file. Worktrees and their
indexes stay untouched. A check is pinned to the reported revision. Run it
again if the branch advances before merging. It verifies the reloadable
candidate only. Keep normal Cargo checks, tests and CI for the whole project.

One person or coordinating agent can stay in the app and take bug reports.
Record the running commit, PID, actions, expected result and observation.
Send each issue to the builder in their worktree. After the fix lands,
repeat the actions and verify that the PID and unrelated state survived.
Exercise the new features together once they have all landed.

Status and check return nonzero on a rejected or unavailable revision. Read
the JSON even on failure. Recast replaces one status file and limits the
diagnostics and list of functions. It does not capture the app's own output.
While status says `activating`, the previous revision is the last one
confirmed. A check can return `busy`. Resume the app if it is paused in a
debugger, then retry. An unreadable acknowledgement stops further updates
with `activation_unknown`. Save state and relaunch in that case.

## State and checkpoints

Ordinary Rust values that live outside the replaced function stay alive.
The running app owns the data. Changes to initialization logic alone do not
re-run initialization. A loop already on the stack keeps its old body, so
put recurring work in named functions like `update` and `draw`.

[recast-state](crates/recast-state/src/lib.rs) is a dependency-free optional
library. Use it from the same revision as the tool.

```toml
[dependencies]
recast-state = { git = "https://github.com/poipoi300/cargo-recast" }
```

```rust
use recast_state::{Fields, Selection};

let mut fields = Fields::default();
*fields.with("audio.gain", || 50_u8) = 81;
let mut trial = fields.clone();
*trial.field::<u8>("audio.gain") = 5;
assert_eq!(fields.get("audio.gain"), Some(&81_u8));

let mut menu = Selection::new("settings/audio/device");
menu.reconcile(&["settings", "settings/audio", "help"], None);
assert_eq!(menu.path(), "settings/audio");
```

- `Selection` keeps the current key when available. On removal, it tries an
  explicit fallback, the nearest surviving ancestor, then the root.
- `Fields` copies a field on first mutable access in a clone. Its values
  follow Rust's `Clone` semantics, so shared handles can still alias. A new
  type gets its default or the supplied fallback. Use `migrate` before reading
  the new type to convert it, `take_reset` to see a fallback and `retain` to
  discard retired keys.
- `Session::offer` encodes app-selected data at a safe point when a preview
  requests it. `restore` returns the bytes in the preview. The two processes
  exchange up to 8 MiB through a temporary file. They never merge state back.
  See the [demo](examples/dashboard/src/main.rs) for the complete loop.

In a preview, the first field type reset emits one bounded warning on
stderr with the field key, both types and the fallback used. It omits
field values. Use stable, non-sensitive keys. If the reset is unexpected,
call `Fields::migrate` before accessing the new type and retry the preview
against the same live state.

Previews share the filesystem and network. Redirect saves to a temporary
directory that Recast removes on exit. Propagate errors so a failed preview
cannot accidentally write to the user's saves.

```rust
let session = recast_state::Session::current();
let saves = session.preview_dir()?.unwrap_or_else(|| "saves".into());
```

Use `Session::is_preview` to disable external actions. Keep handles, secrets
and machine resources out of checkpoints. An app with no checkpoint support
can still use fresh previews.

## What reloads

| Edit | Behavior |
| --- | --- |
| Ordinary free function or non-generic inherent method with named arguments | Compiles changed bodies together. One atomic operation switches the active table of typed function pointers. |
| Method in a concrete trait implementation, such as `impl ui::Frame for Screen` | Updates existing trait objects on their next call. Supports ordinary methods on a non-generic struct or enum declared in the same module. |
| New free helper in an existing module | Compiles with the revision, including helpers with generic parameters or `impl Fn`. Changing a helper also regenerates previously replaced bodies that might call it. |
| New ordinary method with a fresh name on a local struct or enum | Compiles with the edited callers as an extension trait. The type and its non-generic inherent impl must be in the same module. |
| New private `use crate::module::function` with a fresh binding | Supports visible, unambiguous local free functions, aliases and grouped imports. When a glob, trait or item macro makes name resolution uncertain, use a full path or put the `use` inside the edited function. |
| Literal `///` or `//!` text on ordinary functions, methods and modules | Updates the accepted source without consuming a code revision. With `missing_docs` denied, retain a doc comment on documented public items. Attributes that load files or configure code stay significant. |
| Revert | Returns the affected slot to its initial implementation. Other slots stay active. |
| Syntax, compile or load error | Reports the failed candidate and retains the last accepted version. |
| Struct layout, existing signature, module topology, existing module imports, dependencies, linked library code, embedded files or entry point | Requires a deliberate rebuild. Save state first if it must survive a relaunch. |
| Existing generic, async, unsafe, const or macro-generated functions | These are outside the live slot set. Extract ordinary named work if appropriate. |
| Trait definitions, default methods in a trait, generic trait paths and signatures with implicit associated types like `Self::Item` | These remain in the host. Fully qualified types like `<Self as Trait>::Item` can reload. A concrete method body can use the trait's methods, constants and ordinary associated types declared in the impl. Use fully qualified paths for inherited or generic associated types. |
| A typed receiver like `self: Pin<&Self>`, or function-local `static` or `thread_local!` storage | The body stays in the host so an edit cannot silently replace that storage. |

### Limits

- A fresh name must be absent from the original module sources and the
  files rustc read through includes. Comments and strings count too.
  If a generated or external input cannot be inspected, use a local
  import or a free helper. For new methods, the
  compiler checks for conflicts with traits such as `Clone` and `Iterator`.
  An extension trait cannot override an inherent method. If a name is taken, use
  a free helper that takes the object as an argument or a local import.
  New helpers live with the revision. After a relaunch, normal host
  restrictions apply to them, including the one on generic functions.
- The first launch runs Cargo for dependency resolution and to capture the
  selected compiler, features and libraries. It type-checks the original
  binary to discover the files used by rustc. Recast builds a private host
  and indexes its modules once per session. The watcher, checks and previews
  share that index. They read the source snapshot and skip parsing entire
  module trees that still match the host and need no replacement code.
  After an edit, the watcher saves the active overrides with the source.
  A check compares the candidate directly with those overrides. A preview
  starts from the original host and applies the full set of changes.
  They compile changed bodies together in a small dynamic library with the
  original compiler. Recast never silently falls back to a full build.
- Put unrelated functionality in separate module files. A large edited
  file still needs parsing. So do previously edited modules with live
  overrides, modules that export lexical macros with `#[macro_use]`, and
  modules with restricted re-exports. Reverts must clear the right slots
  even if the original file contents have returned.
- Recast rewrites source. Generated files and wider visibility can affect
  paths, macros and lints. It mirrors the binary's module paths, keeps its
  crate name and maps diagnostics inside edited bodies to the original
  lines. Generated declarations can still have different line numbers.
  Unusual module layouts, custom wrappers, cross compilation, dynamically
  constructed include paths, crates with custom allocators and proc-macro-heavy
  entry points may need a normal build. Libraries linked into the selected
  binary are frozen for the session. The app runs inside a child of Recast,
  so process metadata such as `current_exe()` can differ.
- Run the project's normal lint and test commands before shipping a change.
  A partial revision can leave helpers, imports and macros unused. Generated
  builds relax those lints, the general unused and warnings groups, and the
  requirement that types exposed to revision code implement Debug. The original
  binary goes through its normal type check at startup. Explicit prohibitions
  on unsafe code still apply to the edited functions.
- Running calls finish their existing bodies. The next lookup sees the
  active version. There is no frame-wide transaction or runtime rollback
  for faulty application logic, panics or side effects.
- The session retains accepted code while old stack frames, callbacks and
  destructors might reference it. It stops accepting new code after 512
  activations. Close and relaunch explicitly to free those mappings. Temporary
  sources and preview files are scoped to the session. Cargo keeps its
  ordinary dependency cache.
- Literal relative paths in `include!`, `include_str!` and `include_bytes!`
  resolve against a frozen copy of the project inputs. Changes to compiled
  files in local libraries under this project require a rebuild. Files in
  external dependency directories are outside the watched tree.
- Git mode follows local commits to watched source inputs. Runtime reads
  of assets and configuration still use the filesystem. Recast does not
  change a project's asset loader.

## Performance and verification

In the [dashboard measurements](docs/performance.md), a label change
appeared in a median of 40 ms. With 8,000 extra functions in a separate
module it took 48 ms. In the same file it took 196 ms. These are warm
edits on one Linux machine. The report includes CPU use, checkpoint
previews, Git updates, session growth, raw samples and the harness.

For contributor checks, see [AGENTS.md](AGENTS.md).

## License

[MIT](LICENSE).
