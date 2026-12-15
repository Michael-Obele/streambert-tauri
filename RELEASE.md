# Releasing streambert-tauri

Unsigned builds. Nothing in a release is code-signed or notarized yet (owner decision Q5, pending), so Windows SmartScreen and macOS Gatekeeper will warn on first launch. The pipeline is `.github/workflows/release.yml`; this file is how you drive it.

## Cut a release

1. Bump the version in all three places to the same `X.Y.Z`. The workflow refuses to publish if a tag disagrees with any of them.

   | File | Where |
   |---|---|
   | `package.json` | `"version"` at the top of the file |
   | `src-tauri/tauri.conf.json` | `"version"` near the top, next to `productName` |
   | `src-tauri/Cargo.toml` | `version =` in the `[package]` table only. Leave every dependency `version =` line alone. |

   Then refresh the lockfile so it records the new version: run `(cd src-tauri && cargo check)` (or `cargo update -w` there) and commit the updated `src-tauri/Cargo.lock` together with the bump. The CI cache key is a hash of `Cargo.lock`, so a stale lockfile means a stale cache key in the workflow.

2. Sanity-check locally, then commit the bump.

   ```sh
   bun install --frozen-lockfile
   bun run check
   ```

3. Tag and push the tag. That push is the release.

   ```sh
   git tag -a v0.2.0 -m "v0.2.0"
   git push origin v0.2.0
   ```

4. In the Actions tab, watch the `Release` workflow. Tag pushes publish; anything else does not (see Dry run).

## What gets built

| Platform | Runner | Command | Published assets |
|---|---|---|---|
| Linux | `ubuntu-22.04` | `bun run tauri build --bundles deb,rpm,appimage` | `.deb`, `.rpm`, `.AppImage` |
| Windows | `windows-latest` | `bun run tauri build --bundles nsis` | NSIS setup `.exe` |
| macOS (universal) | `macos-latest`, targets `aarch64-apple-darwin` + `x86_64-apple-darwin` | `bun run tauri build --target universal-apple-darwin --bundles dmg` | one universal `.dmg` |

Universal DMG decision (Task 27 micro-fix, 2026-12-14): the old per-architecture matrix (`macos-14`/arm + `macos-13`/Intel) is replaced by a single `macos-latest` job that adds both Rust targets and builds `universal-apple-darwin`, publishing one DMG containing both slices. Reasons: the `macos-13` Intel runner label is retired (actionlint 1.7.12 no longer lists it, so that leg may not schedule), and the in-app updater selects assets by extension only into a single `dmg` slot, so separate arm/x64 DMGs would collapse into one entry anyway. One universal DMG works on every Mac through the existing `dmg` format, with no manual architecture choice. Trade-off: a larger download (both slices) and a longer build. Windows/macOS filenames below are Tauri 2 defaults; they have not been produced by a local build yet (only Linux bundles have).

Windows WebView2: `src-tauri/tauri.conf.json` sets no `bundle.windows.webviewInstallMode` (its `bundle` section has no `windows` key at all), so the Tauri 2 default applies (verified in the installed CLI config schema: `downloadBootstrapper`, silent). The NSIS installer therefore does not embed WebView2; at install time it downloads the WebView2 bootstrapper when the runtime is missing, so that case needs an internet connection. For contrast: `embedBootstrapper` adds only ~1.8MB but still downloads the full runtime online at install, while `offlineInstaller` adds ~127MB, embeds the full runtime, and works offline (the schema also notes `downloadBootstrapper` is not recommended on Windows 7).

## Asset names and the in-app updater

The updater does not use `tauri-plugin-updater`. The frontend (`src/lib/updates.ts`, lines 150-161) reads the latest release's asset list and maps each file **by extension only** (name lowercased, then `endsWith`). The Rust side (`src-tauri/src/commands/updates.rs`) allowlists formats `exe, deb, pacman, dmg, dmg_arm64, appimage, rpm` (lines 85-86) and only downloads from trusted URLs: GitHub `…/Michael-Obele/streambert-tauri/releases/download/…` or Codeberg `/attachments/…`. GitHub release assets satisfy the GitHub rule automatically.

| Updater format | Release asset (version `0.1.0` shown) | Frontend match |
|---|---|---|
| `deb` | `streambert-tauri_0.1.0_amd64.deb` | endsWith `.deb` |
| `rpm` | `streambert-tauri-0.1.0-1.x86_64.rpm` | endsWith `.rpm` |
| `appimage` | `streambert-tauri_0.1.0_amd64.AppImage` | lowercased, endsWith `.appimage` |
| `exe` | `streambert-tauri_0.1.0_x64-setup.exe` (expected Tauri NSIS naming) | endsWith `.exe` |
| `dmg` | `streambert-tauri_0.1.0_universal.dmg` (expected Tauri universal naming; one file for both architectures) | endsWith `.dmg` |
| `pacman` | none in CI releases | endsWith `.pacman` (see Pacman below) |
| (checksum) | `SHA256SUMS.txt` | ignored by the updater; for humans |

Linux note: which format the app installs depends on the machine. Rust detection (`detect_format_pure`) returns `appimage` if `$APPIMAGE` is set, else `pacman` if `pacman` is on PATH, else `rpm` if `rpm` is on PATH, else `deb`. The first three rows above are all published, so each path has an asset.

### macOS: one universal DMG for every Mac

There is exactly one macOS download: the universal DMG. It contains both the Apple silicon (aarch64) and Intel (x86_64) slices, so the same file works on every Mac; there is no architecture choice to make on the release page. This also fixes the old collision: the frontend stores only one `assets.dmg` (assets are mapped by extension only, with no architecture check by filename), and Rust detection on macOS returns `dmg` (never `dmg_arm64`), so the single universal DMG is exactly what the in-app updater's one `dmg` slot expects on both architectures. The universal file is larger than a single-architecture DMG would be; that is the accepted trade-off. Builds are still unsigned, so Gatekeeper may still warn on first launch (see Signing).

## Verifying a download

Every release carries `SHA256SUMS.txt` with one `sha256sum` line per asset, sorted by filename. In the folder with the downloaded file:

```sh
sha256sum -c SHA256SUMS.txt
```

## Dry run (no publish)

Actions tab, `Release`, Run workflow. All three build jobs run and upload workflow artifacts (`linux-deb`, `linux-rpm`, `linux-appimage`, `windows-assets`, `macos-assets`). The publish job only runs on tag pushes (`github.event_name == 'push'` and a tag ref), so a manual run never creates a release and never touches Codeberg — that includes a manual run started from a tag ref, which stays a dry run. Use this after changing the workflow itself.

## Codeberg mirror (optional)

The publish job mirrors the release to Codeberg after the GitHub release exists, but only if the `CODEBERG_TOKEN` repository secret is set. No secret, no mirror, no error.

Setup, once the Codeberg repo `Michael-Obele/streambert-tauri` exists:

Precondition: before cutting a release (step 3), the Codeberg repo must already contain the tagged commit. The mirror creates the release with `target_commitish` set to the workflow's `$GITHUB_SHA`, so a blank or diverged Codeberg repo that lacks that commit makes the API create fail. Satisfy this first: push the tag (which pushes its commit history reachable from the tag) or clone-sync the repo first.

1. Create a Codeberg access token with repository write access.
2. In GitHub: Settings, Secrets and variables, Actions, New repository secret, name `CODEBERG_TOKEN`, value the token.
3. Push the next tag (`git push origin vX.Y.Z`) and confirm the mirror step in the run log.

Alternative: push the tag to Codeberg yourself as well — `git push codeberg vX.Y.Z` (once a `codeberg` remote exists). This satisfies the precondition above because pushing a tag pushes the commit history reachable from it, so the tagged commit itself lands on Codeberg; if you do not push the tag, clone-sync the repo first so that commit is present. The mirror step already targets the released commit explicitly (`target_commitish` set to the workflow's `GITHUB_SHA`), so the Codeberg release points at the same commit either way; pushing the tag directly also ensures the tag exists on Codeberg even if the mirror step is skipped or fails.

Not yet verified: the mirror step's API calls (`POST /api/v1/repos/…/releases`, then one asset upload per file) are written from the current Forgejo API shape (create-release keys `tag_name`/`name`/`body`/`draft`/`prerelease`/`target_commitish`; asset uploads as the `attachment` form field) and have never run against a live Codeberg repo. First real use may still need fixes; the workflow comment on that step lists exactly what to check. If the mirror fails, the run goes red **after** the GitHub release is already published: fix the token or payload, delete any partial Codeberg release, and re-run the publish job (or mirror by hand). The GitHub release stands either way.

Asset URL field tolerance (resolved in code, Task 27 micro-fix): the frontend checker originally read only `browser_download_url` on each asset (the GitHub API field name). It now tolerates both names, `browser_download_url ?? download_url`, in `checkForUpdates` (`src/lib/updates.ts`), with a test (`src/lib/updates.test.ts`, "codeberg assets: download_url fallback when browser_download_url missing") feeding a Codeberg-shaped payload whose assets carry only `download_url`. GitHub-side behaviour is unchanged: GitHub assets carry `browser_download_url`, so the first field still wins and the existing GitHub parse test still passes. What remains unverified is only whether a live Codeberg release payload matches either shape, which the first real mirror will show; the parser no longer depends on which of the two names Codeberg uses.

## Signing (Q5, pending)

Builds are unsigned. Expected user experience: Windows SmartScreen prompt, macOS Gatekeeper block until the user right-clicks Open (or Privacy settings allow it). There are deliberately no signing secrets in this workflow.

When Q5 is decided, signing lands as one change: Tauri bundle signing config for macOS/Windows plus the certificate/notarization secrets. Do not add Tauri *updater* signing keys (`TAURI_SIGNING_PRIVATE_KEY` and friends) unless the updater migrates to `tauri-plugin-updater`; the current custom updater does no signature verification, so those keys would protect nothing.

## Local builds

```sh
bun install --frozen-lockfile
bun run tauri build --bundles deb,rpm,appimage   # Linux (needs the apt deps in the workflow's linux job)
bun run tauri build --bundles nsis               # Windows
rustup target add aarch64-apple-darwin x86_64-apple-darwin        # once, needed by the universal build below
bun run tauri build --target universal-apple-darwin --bundles dmg # macOS, universal (Apple silicon + Intel)
```

Outputs land in `src-tauri/target/release/bundle/<type>/` (macOS: `src-tauri/target/universal-apple-darwin/release/bundle/dmg/`).

## Pacman / Arch (manual, not in CI)

Choice made for this pipeline: pacman is **excluded** from CI publish. Tauri 2.13's pacman bundle produces `streambert-tauri_<version>_x86_64.tar.gz` plus `PKGBUILD` and `.SRCINFO` (an AUR source bundle), not a `.pacman` package, so it can never satisfy the updater's `.pacman` asset slot. Publishing it anyway would only add a confusing extra file.

On an Arch machine today:

```sh
bun run tauri build --bundles pacman
# in src-tauri/target/release/bundle/pacman/: PKGBUILD, .SRCINFO, *.tar.gz
makepkg -si   # in that folder, once the PKGBUILD source points at your hosted tarball
```

For a published AUR package, host the tarball, point the PKGBUILD `source` at its URL (the bundler's own note says the same), and update the AUR repo. Arch users of the in-app updater will keep landing on the manual path until someone either builds a real `.pkg.tar.*` in the pipeline or removes the `pacman` branch from format detection. Owner call, not made here.

## Rollback

A bad release is unpublished by deleting it; the app's updater only ever offers the latest stable release, so deleting reverts the offer.

```sh
gh release delete v0.2.0 --yes          # GitHub release + assets
git push origin :refs/tags/v0.2.0       # remote tag
git tag -d v0.2.0                       # local tag
```

Then fix the version files and tag a fresh `vX.Y.Z` (never reuse the deleted number if anyone may have downloaded it). If the Codeberg mirror published, delete that release on Codeberg too, by hand if the token step is still broken. Users who already installed the bad build keep it until a newer release exists; there is no silent downgrade.