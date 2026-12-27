# Contributing to rokast

Thanks for helping. rokast talks to hardware nobody has all of (Wi-Fi chips, drivers, TVs, desktops), so a
report from your setup is as useful as code.

## Reporting a problem (or that it works)

Open a [Hardware report](https://github.com/papacasper/rokast/issues/new?template=hardware-report.md). It asks for:

- what you tried and what happened, with the exact error;
- the output of `rokast doctor --report`, run **right after** the failed attempt: it includes the last Wi-Fi
  Direct join failure (the full logs are in `~/.cache/rokast/join-failures/`);
- your TV model (Settings > System > About on the TV).

Remove anything you'd rather not share: the report shows your TV's IP and Wi-Fi Direct address, your computer's
name, and your user name in file paths. "It works on my hardware" reports are welcome too: they fill in the compatibility list in the README.

## Branches

| Branch | What it holds | Published as |
|---|---|---|
| `alpha` | every merged change | `X.Y.Z-alpha.N` pre-release |
| `beta` | changes moved up from alpha once they have worked on a real TV | `X.Y.Z-beta.N`, `X.Y.Z-rc.N` pre-releases |
| `main` | the current stable release | `X.Y.Z` (what `rokast update` and the packages install) |

**Open pull requests against `alpha`**, from a branch named for the change (`fix/...`, `feat/...`, `docs/...`).
Changes move up alpha -> beta -> main at release time; nothing is merged straight into beta or main.

## Setting up

You need Rust (cargo) 1.92 or newer, the GTK 4 development files and shellcheck:

```bash
# Arch/Manjaro: sudo pacman -S --needed rust gtk4 shellcheck
# Fedora:        sudo dnf install cargo gtk4-devel ShellCheck
# Debian 13, Ubuntu 24.04 (their `cargo` package is too old):
#                sudo apt install rustup libgtk-4-dev shellcheck && rustup default stable
git clone https://github.com/papacasper/rokast && cd rokast && git checkout alpha
scripts/build-supplicant   # the patched wpa_supplicant; only needed to mirror for real
```

The [Development](README.md#development) section of the README lists every test and the source layout.
[docs/how-it-works.md](docs/how-it-works.md) explains the Wi-Fi Direct and Miracast parts, including what did not
work.

## Before you open a pull request

1. `bash tests/check.sh` prints `check: ok` (formatting, clippy, all tests, shellcheck). GitHub runs the
   same checks on your pull request (the `ci` workflow, plus `wayland` when capture code changes); running them
   first saves a round trip.
2. A fix comes with a test that fails without it, where one is possible.
3. A change users would notice gets a line under `## Unreleased` at the top of `CHANGELOG.md`, in plain words
   (what changed for them, the issue number if there is one).
4. Say in the PR what you tested it on: distro, desktop and X11/Wayland, Wi-Fi chip and driver, TV model, or
   "not run against a TV". Changes to joining, capture or streaming are only promoted past alpha after they have
   worked on a real TV.

Keep source files under 1000 lines.

Keep a pull request to one change. Commit messages: a short subject saying what changed, with the issue number
in parentheses when there is one, e.g. `ffmpeg 9.1: pass -thread_queue_size only when ffmpeg takes it on an input (#8)`.

## The privileged helper

`rokast-helper` (`src/rokast-core/src/privops.rs`) runs as root and only performs operations from a fixed allowlist
(specific `wpa_cli`, `iw`, `ip` and `dhcpcd` commands, starting the patched supplicant from a trusted path, and
the display files `SCREEN=extend` writes). Changes
to it get extra scrutiny: keep the allowlist as narrow as the feature needs, and add a case to
`src/rokast/tests/helper.rs` for what it must accept and what it must still refuse.

## Releases

Releases are cut by the maintainer, following [playbooks/release.md](playbooks/release.md).

## License

By contributing you agree your contribution is licensed under the project's [MIT license](LICENSE). Changes to
`patches/hostap-2.11-roku.patch` fall under hostap's BSD license, like the rest of that patch.
