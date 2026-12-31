# Upgrade Port OS

How you upgrade depends on how you installed `portos`. An archive install updates itself with `portos update`. An installer or package manager install is upgraded by that installer or package manager. Either way, the Port OS home is not touched.

> **Status (development builds).** No release has been published, and release signing and release channels are not set up yet. `portos update` installs only a release signed by a key built into the binary, and no build has one yet, so every build available today refuses to update with [`UPDATE_NO_TRUSTED_KEY`](../reference/errors.md#update_no_trusted_key). No release channel is built in either. This guide describes how upgrading works once signed releases exist. None of the packages below is published yet.

## Which way to upgrade

| How you installed | How to upgrade |
|---|---|
| The standalone archive ([install guide](install-cli-archive.md)) | `portos update`, below |
| The Debian package (`.deb`) | Install the newer package with APT, below |
| The macOS package (`.pkg`) | Install the newer package, below |
| The Windows installer (MSI) | Run the newer MSI |
| Homebrew | `brew upgrade portos` |
| winget | `winget upgrade <identifier>` |

`portos update check` tells you which applies: with `--json`, its `managedBy` field names the installer that owns this binary (`msi`, `pkg`, `deb`, `homebrew` or `winget`), or is `null` for an archive install.

## What an upgrade keeps

An upgrade replaces the program, never the home. Everything in the home stays as it was:

- your configuration (`portos.toml` and the instance files);
- the plugins installed in the home, and each instance's data;
- plugin secrets and the Port OS Cloud link, under `private/`;
- the installation identity, `state/installation.json`, so route IDs do not change.

An upgrade never grants new permissions: computer-use consent, what you share with Port OS Cloud and the MCP settings stay as they are. For the same reason, the plugins installed in the home are not upgraded with the program; see [Update the bundled plugin](#update-the-bundled-plugin).

## Upgrade an archive install

`portos update` takes a signed release from a release directory or from a release channel. It needs write access to the folder that holds `portos`, which you have for a per-user archive install.

Before it changes anything, it checks that:

1. `release.json` is signed (`release.json.sig`) by a release key built into this binary;
2. the release metadata has not expired;
3. the release is not older than the running version;
4. this platform's archive matches the SHA-256 in the signed metadata.

If any check fails, nothing changes. Each failure has its own entry in the [error reference](../reference/errors.md#updates).

### From a release directory

A release directory holds `release.json`, `release.json.sig` and the archives. See what would change first, then update:

```sh
portos update --from <dir> --dry-run
portos update --from <dir>
```

`--from` reads only that directory and makes no network requests.

### From a release channel

A release channel is a web address that serves the same files. Pass it with `--url`, or set it once in `config/portos.toml`:

```sh
portos update check --url <url>
portos update --url <url>
```

```toml
[update]
url = "http://127.0.0.1:8080/portos/"   # a local mirror; any other channel must be https://
```

With `[update] url` set, `portos update check` and `portos update` need no `--url`. The channel must use `https://`; plain `http://` is accepted only on a loopback address. No channel is built in, so without `--from`, `--url` or `[update] url`, `portos update` fails with [`UPDATE_NO_SOURCE`](../reference/errors.md#update_no_source).

`portos update check` downloads and verifies only `release.json` and its signature, and says whether the channel has a newer version. It changes nothing. `portos update` downloads the archive only after the signed metadata verifies, puts it beside the binary while it checks it, and removes it afterwards. Network access is only to the channel you give; see the [changelog](../../CHANGELOG.md) for exactly what is sent.

### What changes beside the binary

The update unpacks the archive beside the binary and swaps in the new files. The previous ones are kept with `.old` added to the name:

| Replaced | Kept as |
|---|---|
| `portos` (`portos.exe` on Windows) | `portos.old` (`portos.exe.old`) |
| `plugins/` | `plugins.old/` |
| `wifedive` or `wifedive.exe` | `wifedive.old` or `wifedive.exe.old` |
| `WIFEDIVE.md` | `WIFEDIVE.md.old` |
| `portos-tray` (macOS) or `portos-tray.exe` (Windows) | `portos-tray.old` or `portos-tray.exe.old` |
| `portos-mac-backend` (macOS) | `portos-mac-backend.old` |
| `portosw.exe` (Windows) | `portosw.exe.old` |

If any replacement fails, the updater restores the original files. Each update keeps `.old` copies only for the files it replaces.

On Windows and macOS, the updater replaces the tray alongside `wifedive` when the archive includes it. If the tray was running during an update or rollback, quit it before running `wifedive grok --settings` to open settings with the newly installed tray.

If you run the daemon as a per-user service from `portos service install`, the update restarts it on the new version. A daemon you started in a terminal keeps running the old version until you restart it:

```sh
portos stop
portos daemon
```

### Update the bundled plugin

The update replaces the `plugins` folder beside the binary, not the plugins installed in the home. To use the new computer-use plugin, install it from the updated folder (on Windows and macOS, likewise `<folder>/plugins/rtc-receiver` for the RTC receiver):

```sh
portos plugin install --from <folder>/plugins/computer-use
```

`<folder>` is the folder that holds `portos`. If the plugin's version changed, set `version` under `[instance]` in the instance's file to the new version; the daemon applies the change. If the version is the same, add `--force` to replace it.

### Roll back

To go back to the binary the last update replaced:

```sh
portos update --rollback --dry-run
portos update --rollback
```

This exchanges `portos` and `portos.old` along with the previous copies of the files and folders listed above. The newer files become the `.old` ones, so running `portos update --rollback` again undoes the rollback. A registered per-user service is restarted, as after an update. The previous binary is the one this install ran before, so it is not verified again.

If there is no `portos.old`, the rollback fails with [`UPDATE_NO_PREVIOUS`](../reference/errors.md#update_no_previous) (exit code 7). Only an update keeps one, so you cannot roll back past the version you first installed.

`portos update` itself never installs an older release: it refuses one with [`UPDATE_DOWNGRADE`](../reference/errors.md#update_downgrade).

## Upgrade an installer or package manager install

The installers mark the binary they install (winget's installs are recognised by the folder winget puts them in), and `portos update` and `portos update --rollback` refuse to replace it with [`UPDATE_MANAGED_INSTALL`](../reference/errors.md#update_managed_install) (exit code 8). Replacing the file would leave the installer's record of it wrong. The message says how to upgrade instead. `portos update check` still reports new releases.

**Debian package.** Install the newer package with APT. It restarts `portos.service` on the new version and keeps `/etc/portos`, `/var/lib/portos` and `/var/cache/portos`:

```sh
sudo apt install ./portos_<version>_<arch>.deb
```

Once the package comes from an APT repository, `sudo apt upgrade portos` does the same. There is no Port OS APT repository yet.

**macOS package.** Install the newer package. It stops the LaunchDaemon, replaces the program and starts it again, keeping `/Library/Application Support/PortOS`:

```sh
sudo installer -pkg portos-<version>-macos-<arch>.pkg -target /
```

**Windows installer (MSI).** Run the newer `portos-wifedive-<version>-windows-x64.msi`. It quits the tray, stops the daemon and replaces the older one; the tray starts again afterwards, and start at sign-in stays off if you turned it off.

**Homebrew.** Run `brew upgrade portos`. If you use the per-user service, run `portos service install` again afterwards so it points at the new binary.

**winget.** Run `winget upgrade <identifier>` with the identifier you installed it with. `portos update` refuses a winget install, which it recognises by the `WinGet\Packages` folder winget unpacks it into.

Plugins installed in the home are not upgraded by any of these; see [Update the bundled plugin](#update-the-bundled-plugin). Install the new plugin from the package's own plugin folder: the Debian and macOS package folders are listed in [running as a daemon or service](run-as-daemon.md), and Homebrew prints its folder after it installs.

## Upgrade notes by release

No release has been published yet, so there are no upgrade notes. Each release's notes will be in its section of the [changelog](../../CHANGELOG.md), under `### Upgrade notes`: what changes when you upgrade from the previous release, and anything you need to do.
