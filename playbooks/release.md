# Release rokast

Goal: a GitHub Release `vX.Y.Z` with `rokast-X.Y.Z-x86_64-linux.tar.gz` (source + prebuilt desktop app),
`rokast-ui-x86_64-linux`, `rokast_X.Y.Z_amd64.deb`, `rokast-X.Y.Z-1.x86_64.rpm`, `SHA256SUMS` and `SHA256SUMS.sig`;
then the AUR packages updated. Since 2026-12-26 the release is built, signed and published on GitHub again, by the
`release` workflow (`.github/workflows/release.yml`; `gh workflow list --all` shows it `active`), on the free
standard `ubuntu-22.04` runner of this public repo. Pushing the `vX.Y.Z` tag starts it. `scripts/release-local`
does the same steps on this computer and is kept only as a fallback, for when the workflow run fails and no release
was published. The `ci` and `wayland` workflows also run on GitHub (owner's decision 2026-12-07) on pushes to
alpha/beta/main and on pull requests; the release branch should be green before `scripts/release`. Editing workflow files needs the `workflow` scope on the gh token
(`gh auth refresh -h github.com -s workflow`).

Pre-release (`X.Y.Z-alpha.N`, `-beta.N`, `-rc.N`): same steps; it is published as a GitHub pre-release, which
`rokast update` and the update notice skip on the default `stable` channel (it reads `/releases/latest`), so only
people who download it or chose the `beta` or `alpha` channel get it.
The .deb/.rpm carry `X.Y.Z~beta.N` inside (sorts before X.Y.Z), file names keep `X.Y.Z-beta.N`. **No AUR update for a
pre-release.**

## Branches

Each stage is published from its own long-lived branch; `scripts/release` refuses any other.

| Branch | Holds | Releases from it |
|---|---|---|
| `alpha` | every merged change, newest first | `X.Y.Z-alpha.N` |
| `beta` | what alpha had at the last promotion | `X.Y.Z-beta.N`, `X.Y.Z-rc.N` |
| `main` | what has shipped as stable; the GitHub default branch (the AUR `rokast-git` builds it) | `X.Y.Z` |

- Work happens on a topic branch (`fix/...`, `feat/...`); its PR targets **`alpha`**, never main or beta.
- Exception: changes that ship no code to users may go straight to `main`: docs GitHub shows from the default branch
  (`README.md`, `CONTRIBUTING.md`, `.github/ISSUE_TEMPLATE/`), CI config (`.github/workflows/`) and fixes to tests
  alone (e.g. a test that went stale and turns every branch red). Then `scripts/promote main beta` and
  `scripts/promote beta alpha` the same day so the lower branches have them.
- Code moves only upward, with `scripts/promote`: `scripts/promote alpha beta` before a beta or rc,
  `scripts/promote beta main` before a stable release. Then `scripts/release` on that branch.
- After a stable release and its AUR commit: `scripts/promote main beta`, then `scripts/promote beta alpha`, so
  the release and packaging commits reach the lower branches and the next promotion merges cleanly.
- Each branch keeps its own `VERSION`; `scripts/release` sets it. `scripts/promote` merges conflicts in the
  version files (VERSION, both Cargo.toml, both Cargo.lock) line by line with rokast's own version set to the target's,
  so both branches' dependency changes survive; a real clash, or a conflict in any other file, stops it for a person
  (`tests/test_promote.sh`).
- Delete a topic branch once its PR is merged (`gh pr merge --delete-branch`). Local test builds
  (`local/...`) are deleted once their version is released or dropped.

## Version stages

Versions are semver, `X.Y.Z` with an optional `-alpha.N`, `-beta.N` or `-rc.N` (scripts/release and scripts/install
accept nothing else). Never a 4-part version (`0.0.0.1`: Cargo refuses it) and never a lower `X.Y.Z` than one already
published (0.8.2 is on the AUR, 0.9.0-beta.3 on GitHub: `0.0.x` would sort as older, so `rokast update`, pacman, apt
and dnf would never offer it).

| Stage | Example | Rule: use it when | Published as |
|---|---|---|---|
| alpha | `0.10.0-alpha.1` | new features merged, **not yet run on real hardware** (passes `tests/check.sh` and the package tests only) | GitHub pre-release |
| beta | `0.10.0-beta.1` | feature-complete for this version, **worked on at least one real TV**, waiting on testers | GitHub pre-release |
| rc | `0.10.0-rc.1` | no known bugs left, testers' reports in, final check before stable | GitHub pre-release |
| stable | `0.10.0` | the rc had no new problems | GitHub release + AUR |

- Order within one `X.Y.Z`: alpha < beta < rc < stable. A stage can only move forward: once `X.Y.Z-beta.1` is out,
  the next alpha is in the next version (`0.9.0-beta.3` is out, so the next alpha is `0.10.0-alpha.1`).
- Bump `N` for each new build of the same stage (`beta.3` -> `beta.4`). Start each stage at `.1`.
- Pick `X.Y.Z` when the alpha starts: a version that adds features is a minor bump (`0.9.0` -> `0.10.0`); a version
  that only fixes bugs is a patch bump (`0.9.0` -> `0.9.1`) and may skip alpha.
- Check before step 1: the new version sorts above every published tag:
  `printf '%s\n' "$(git tag -l 'v*' | sed 's/^v//')" NEW | sed 's/-/~/' | sort -V | tail -1` prints NEW with `-`
  written as `~` (the `~` makes `sort -V` put pre-releases before their stable version).
- Local test builds that are not released (installed from a branch with `scripts/install`) take the next free number
  of the stage they are at, in `VERSION` on that branch only; do not tag or publish them.

## Steps

1. Pick the version by the rules in "Version stages" above. Add a `## X.Y.Z` section at the top of `CHANGELOG.md`
   (user-facing changes, short bullets; rename `## Unreleased` and drop its reminder line if there is one). For a
   beta, rc or stable, first `scripts/promote` (see Branches). Commit the CHANGELOG on the release branch and push it.
2. `scripts/release X.Y.Z`. It refuses unless on the stage's branch (alpha / beta / main), clean, in sync with origin, tag new, CHANGELOG section present;
   runs the Rust tests (workspace + desktop app); writes `VERSION` and `ui/Cargo.toml`; commits "Release vX.Y.Z" if anything changed; tags; pushes
   the branch and the tag. Pushing the tag starts the `release` workflow on GitHub. (Its last line still says to run
   `scripts/release-local`; do not, unless the workflow run fails, see step 3.)
3. Watch the run: `gh run list --workflow release.yml --limit 3`, then `gh run watch <run-id> --exit-status`. On an `ubuntu-22.04` runner it checks
   out the tag, checks that the tag == VERSION == `ui/Cargo.toml` and that the CHANGELOG section exists, tests and builds
   the desktop app, the `rokast` command and the helper, builds the .deb and the .rpm and install-tests them in clean
   ubuntu:22.04 and fedora:43 containers (`tests/test_pkg_deb.sh`, `tests/test_pkg_rpm.sh`), packages the tarball, signs
   `SHA256SUMS` with `scripts/sign-release` using the repository secret `ROKAST_SIGNING_KEY`, and publishes with that CHANGELOG section as notes. A pre-release (the tag contains `-alpha.`, `-beta.` or
   `-rc.`) is published with `--prerelease --latest=false`, so it is marked as a pre-release and never becomes
   "latest"; a stable tag is published as a normal release. The workflow can also be started by hand, on the tag
   (`gh workflow run release.yml --ref vX.Y.Z`) or from a branch with the tag input
   (`gh workflow run release.yml --ref main -f tag=vX.Y.Z`); it refuses anything that is not an existing release tag.
   **Fallback only** if the run failed and `gh release view vX.Y.Z` finds no release: `sudo systemctl start docker` if
   it is not running, then `scripts/release-local X.Y.Z`, which does the same steps here, signs with the release key
   (read from the vault note "rokast release signing key", or `$ROKAST_SIGNING_KEY` / `$ROKAST_SIGNING_KEY_FILE`;
   never put it in the repo), runs the signature, checksum, version and ldd checks of Verify on the files, publishes
   (`--prerelease --latest=false` for a pre-release) and checks the asset list. Output stays in `dist/X.Y.Z/`.
   `ROKAST_RELEASE_NO_PUBLISH=1` runs everything but the upload. Never run `scripts/release-local` for a tag the
   workflow published, or the release would be published twice. The public keys are `config/release-signers`.
4. AUR (below), once the release is verified. Not for a pre-release.
5. Refresh the wiki's copy of the docs: `git fetch origin && scripts/wiki-sync` (copies the user pages from
   `origin/main`; run it too after a docs change goes straight to main). Ends `published` or `already up to date`.

## Verify (all must pass)

- The `release` workflow run for `vX.Y.Z` ends green (`gh run list --workflow release.yml`). If the fallback was
  used instead, `scripts/release-local X.Y.Z` ends with `release-local: published vX.Y.Z`.
- `gh release view vX.Y.Z --json isPrerelease -q .isPrerelease` -> `true` only for a pre-release.
- `gh release view vX.Y.Z --json assets -q '.assets[].name'` lists the tarball, `rokast-ui-x86_64-linux`, the `.deb`, the `.rpm`,
  `SHA256SUMS`, `SHA256SUMS.sig`.
- Download into an empty scratch dir; `ssh-keygen -Y verify -f config/release-signers -I rokast-release -n rokast-release
  -s SHA256SUMS.sig < SHA256SUMS` prints `Good "rokast-release" signature`; `sha256sum -c SHA256SUMS`; extract, `rokast-X.Y.Z/scripts/rokast version` prints X.Y.Z,
  and `ldd rokast-X.Y.Z/ui/target/release/rokast-ui | grep 'not found'` prints nothing on this laptop.

## AUR (`rokast` and `rokast-git`)

The PKGBUILDs live in `packaging/aur/<pkg>/`; this repo is their source of truth, the AUR repos are copies.

1. `packaging/aur/update X.Y.Z`: sets pkgver, pkgrel=1 and the release archive's sha256 in `rokast/PKGBUILD`,
   regenerates both `.SRCINFO`.
2. `bash tests/test_pkg_arch.sh rokast` (docker; `sudo systemctl start docker` if it is not running) -> `all ok`:
   clean-container makepkg with check(), namcap, install, doctor from `/usr/bin`. It builds from the working tree, so
   step 1's sha256 is not exercised here; makepkg in step 4 checks it.
3. Commit "AUR: rokast X.Y.Z" and push to main.
4. Push to the AUR, **only with the user's go-ahead** (their AUR account and SSH key). Prerequisites, checked first:
   the AUR host key is in `~/.ssh/known_hosts`, compared with the fingerprints on https://aur.archlinux.org (bottom
   of the page) before adding; `ssh -o BatchMode=yes aur@aur.archlinux.org help` gets past `Permission denied
   (publickey)` (else the user adds `~/.ssh/id_ed25519.pub` under My Account > SSH Public Key at aur.archlinux.org).
   The first push of a new package name creates it on the AUR. If ssh stalls at `expecting SSH2_MSG_KEX_ECDH_REPLY`
   (the post-quantum key exchange's large packets get dropped on this network), use
   `export GIT_SSH_COMMAND="ssh -o KexAlgorithms=curve25519-sha256 -o IPQoS=none -o BatchMode=yes"`. `IPQoS=none` is
   required here (2026-10-14): with SSH's default QoS marks the connection authenticates, then "Connection reset by
   peer" on every clone/push (20 retries failed); without them it works first time. Still retry after 15 s if reset.
   `git clone ssh://aur@aur.archlinux.org/rokast.git <scratch>/aur-rokast`, copy `PKGBUILD`, `.SRCINFO` and
   `rokast.install` in,
   `makepkg --verifysource` there (checks the sha256 against the published archive), commit "Update to X.Y.Z", push.
   `rokast-git` only needs a push when its PKGBUILD changes (its pkgver comes from git).
5. Verify: `curl -s 'https://aur.archlinux.org/rpc/v5/info?arg[]=rokast' | python3 -I -m json.tool` shows Version X.Y.Z-1
   (the RPC lags new packages by minutes; `https://aur.archlinux.org/packages/rokast` shows "Package Details: rokast X.Y.Z-1" at once).

## If the release workflow fails

Look at the failed step (`gh run view <run-id> --log-failed`). If the release was not published
(`gh release view vX.Y.Z` finds nothing) and the failure was the runner or GitHub, the fallback
`scripts/release-local X.Y.Z` can publish it. If the workflow published a broken release, or the fallback fails too,
fix on the release branch, then move the tag: `git tag -d vX.Y.Z; git push origin :refs/tags/vX.Y.Z`, delete a half-made release with
`gh release delete vX.Y.Z -y`, and run `scripts/release X.Y.Z` again (it skips the bump commit when nothing changed);
pushing the new tag starts the workflow again.

## Notes

- Prebuilt UI needs GTK >= 4.6 and glibc >= 2.35 (Ubuntu 22.04 build). The tarball does NOT ship the patched
  wpa_supplicant (users build it against their own libnl/OpenSSL); the .deb and the AUR packages do, in
  `/usr/lib/rokast/wpa_supplicant`, built from the w1.fi 2.11 tarball (sha256 pinned in `packaging/deb/build-deb` and
  the PKGBUILDs; keep them equal).
- The .deb is also tested on ubuntu:24.04 and debian:12: `ROKAST_DEB_IMAGE=debian:12 bash tests/test_pkg_deb.sh <deb>`.
- Never add AI attribution to release commits or notes.
