# Commands

[Back to the README](../README.md)

Type these in a terminal. Words in `<angle brackets>` are yours to replace; leave out the brackets.

## Start here

| To do this | Type |
|---|---|
| Check that your computer is ready | `rokast doctor` |
| Find the TVs on your network | `rokast list` |
| Show your screen on a TV | `rokast start "Living Room"` |
| Stop | press `Ctrl+C` |
| Open the app window instead | `rokast ui` |

On the TV first: **Settings > System > Screen mirroring > Screen mirroring mode = Prompt** (or Always allow).

## Mirroring

| To do this | Type |
|---|---|
| Mirror to a TV by name | `rokast start "<TV name>"` |
| Mirror to the TV saved in your settings (`TARGET`) | `rokast start` |
| Reach a TV that is not on your network | `rokast start --mac <TV's Wi-Fi MAC>` |

The MAC is on the TV under **Settings > Network > About**, as **Wireless MAC address**.

## Change one thing for one run

Put these in front of `rokast start`. They can be combined.

| To do this | Type |
|---|---|
| Use the TV as a second screen ([which desktops can](second-screen.md#second-screen)) | `SCREEN=extend rokast start "Living Room"` |
| Put that second screen on the left (X11) | `SCREEN=extend EXTEND_SIDE=left rokast start "Living Room"` |
| Play sound on the TV and this computer | `AUDIO=both rokast start "Living Room"` |
| Send no sound | `AUDIO=off rokast start "Living Room"` |
| Send one app's sound only | `AUDIO=app:Firefox rokast start "Living Room"` |
| Smoother motion | `FPS=60 rokast start "Living Room"` |
| Sharper picture (more Wi-Fi use) | `BITRATE=20M rokast start "Living Room"` |
| Picture stutters on weak Wi-Fi | `BITRATE=6M rokast start "Living Room"` |
| Fix sound that arrives late | `AUDIO_DELAY=-200 rokast start "Living Room"` |
| Pick which monitor to mirror (X11) | `MONITOR=<name> rokast start "Living Room"` |

## Keep a setting

```bash
rokast config                                             # shows where the settings file is
mkdir -p ~/.config/rokast && nano "$(rokast config)"      # edit it
```

Write one setting on each line, for example `TARGET=Living Room` or `AUDIO=both`. All settings are listed in
[Usage](usage.md#configuration-configrokastrokastconf).

## When something is wrong

| To do this | Type |
|---|---|
| Check everything | `rokast doctor` |
| Put sound and screen back after a crash | `rokast doctor --fix` |
| Collect a report to attach to a bug, with the logs of your last 5 mirrors | `rokast report` |
| Test screen capture without a TV (5 seconds) | `rokast selftest` |
| Test for longer and keep the video | `rokast selftest --seconds 30 --out test.mp4` |

See also [Troubleshooting](troubleshooting.md).

## Information

| To do this | Type |
|---|---|
| List the sound outputs and the apps playing sound | `rokast audio` |
| List your monitors (X11 only) | `rokast monitors` |
| Show the name the TV sees for this computer | `rokast name` |
| Show the version | `rokast version` |
| Show the version and whether there is a newer one | `rokast version --check` |
| Show a short list of all commands | `rokast help` |

## Updating

| To do this | Type |
|---|---|
| Update to the newest release | `rokast update` |
| Only check, change nothing | `rokast update --check` |
| Update without being asked to confirm | `rokast update --yes` |
| Go back to the previous version | `rokast update --rollback` |
| Also get beta releases | `rokast update --channel beta` |
| Also get alpha releases (untested on real hardware) | `rokast update --channel alpha` |
| Return to stable releases | `rokast update --channel stable` |

`--rollback` is for installs made with `scripts/install`. See [Updating](usage.md#updating).

## App window and tray

| To do this | Type |
|---|---|
| Open the app window | `rokast ui` |
| Start hidden in the system tray | `rokast ui --tray` |

## For scripts

`rokast list --json`, `rokast monitors --json`, `rokast audio --json` and `rokast version --check --json` print JSON.
