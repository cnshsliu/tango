# Release workflow

Use `scripts/release.sh` from the repository, not a hand-written sequence of per-crate builds. It does not commit, tag, push, or publish.

## Local build and install

- `scripts/release.sh build` runs the locked workspace build once (including Swarm), builds the independent TUI once, checks its version and atomically refreshes `target/release/tango-tui`.
- Only when an install is requested: `scripts/release.sh install --bin-dir "$HOME/.local/bin"`. This uses the existing artifacts. It checks all five executables, stages copies, then renames each into place, replacing existing files or links. It installs `tango`, `tang`, `tango-tui`, `tango-serve`, `tango-acp`, `tango-guard` and `tango-swarm-runtime`. Use an absolute destination outside the build trees.

## Version release

1. Write `docs/releases/vX.Y.Z.md`: title `# tango vX.Y.Z`, then `## English` and `## 中文` with content.
2. Run `scripts/release.sh prepare X.Y.Z`. It stages crate manifests, the desktop config and the three lockfiles outside the checkout. Cargo updates the workspace, TUI and desktop lockfiles offline before any staged changes are copied back. A local dependency index/cache is required.
3. Review the diff and run `scripts/release.sh check X.Y.Z`. This checks notes, manifests, Tauri version and the **full locked Cargo metadata** for all three projects. It can download missing dependencies. A stale lock is a failure, not a reason to drop `--locked`.
4. Run the repository tests and guards. Commit the release files and tag that commit only after checks pass. Push the tag only for an explicitly requested release. CI checks the tag version before packaging. A pushed tag is not a published release: verify the GitHub release and its assets before announcing availability.

`sh scripts/test-release.sh` exercises a disposable three-project fixture, including stale-lock rejection and an isolated install. End users should use `install.sh` or `install.ps1` for the published packages.
