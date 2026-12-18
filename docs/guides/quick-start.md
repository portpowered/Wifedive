# Quick start

Install `portos`, link it to your Port OS account with a device code, and share a device with Port OS Cloud. It takes about ten minutes. The [getting-started guide](getting-started.md) covers the same ground in more depth, and [installing the archive](install-cli-archive.md) explains each install step.

On Windows, the installer (`portos-wifedive-<version>-windows-x64.msi`) is quicker: it installs everything and starts the tray, whose first window shows Port OS Wifedive starting, then lets you choose your agent from a carousel (each says hello in its voice; click it to hear more), check Codex and decide about the camera. See [the tray launcher](cli.md#the-tray-launcher-portos-tray). The steps below are for the archive, and for linking to Port OS Cloud either way.

> **Status (pre-release).** Releases are unsigned pre-releases: macOS archives are not notarized and Windows binaries carry no Authenticode signature, so your system may warn you the first time you run them. The bundled plugins are unsigned too; they load because they come with `portos` (see [plugin signatures](cli.md#plugin-signatures)).

## 1. Download

Open [the releases page](https://github.com/portpowered/portos-wifedive/releases) and download two files from the newest release: `SHA256SUMS`, and the archive for your computer.

| Computer | Archive |
|---|---|
| Windows | `portos-<version>-windows-x64.zip` |
| Mac with Apple silicon | `portos-<version>-macos-arm64.tar.gz` |
| Mac with an Intel processor | `portos-<version>-macos-x64.tar.gz` |
| Linux | `portos-<version>-linux-amd64.tar.gz` or `-linux-arm64.tar.gz` |

[Check the archive against `SHA256SUMS`](install-cli-archive.md#check-the-archive) before you unpack it.

## 2. Install

On Windows, in PowerShell (no administrator rights needed):

```powershell
Expand-Archive portos-<version>-windows-x64.zip -DestinationPath "$env:LOCALAPPDATA\Programs"
Rename-Item "$env:LOCALAPPDATA\Programs\portos-<version>-windows-x64" portos
$dir = "$env:LOCALAPPDATA\Programs\portos"
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$dir", "User")
```

On macOS or Linux:

```sh
mkdir -p ~/.local/opt
tar -xzf portos-<version>-<platform>.tar.gz -C ~/.local/opt
mv ~/.local/opt/portos-<version>-<platform> ~/.local/opt/portos
echo 'export PATH="$HOME/.local/opt/portos:$PATH"' >> ~/.zprofile   # ~/.profile on Linux
```

Open a new terminal and check it:

```sh
portos --version
```

## 3. Create your home

```sh
portos init
portos doctor
```

`portos init` creates the folder where Port OS keeps its configuration and data (`%LOCALAPPDATA%\PortOS` on Windows, `~/Library/Application Support/PortOS` on macOS, `~/.local/share/portos` on Linux). `portos doctor` should end with `No problems found.`

## 4. Link to your Port OS account

Request a device code:

```sh
portos cloud link
```

It prints a code and an address, opens the address in your browser, and waits:

```text
To link this computer to Port OS Cloud, open https://portoperatingsystem.com/oauth/device/verify and enter the code ABCD-EFGH
Waiting for approval...
```

1. Sign in to your Port OS account on the page.
2. Check that the code on the page is the one in your terminal, and approve.

The command then prints the link. The code works once and expires after a few minutes; if it does, run `portos cloud link` again. On a computer without a browser, open the address on your phone instead. `portos cloud status` shows `"linked": true` from now on.

Linking shares nothing yet. Steps 5 and 6 choose what Port OS Cloud can reach.

## 5. Add a device

Each kind of device comes from a plugin. The archive bundles two: computer use, and on Windows and macOS the RTC receiver, which shows a caller's video on this computer and plays its audio. This step sets up the receiver.

Install the plugin from the archive. It is unsigned, but it loads without `allow_unsigned`, because it is the copy bundled with the `portos` you run:

```sh
portos plugin install --from ~/.local/opt/portos/plugins/rtc-receiver                 # macOS
portos plugin install --from "$env:LOCALAPPDATA\Programs\portos\plugins\rtc-receiver"   # Windows
```

Create an instance of it, `config/instances.d/live.toml`:

```toml
schema_version = 1

[instance]
id = "live"
plugin = "rtc-receiver"
version = "0.1.0"
enabled = true

[config]
name = "This computer (live view)"
```

Check it:

```sh
portos config validate
portos devices list
```

`portos devices list` shows `live/receiver`. For other devices, such as Philips Hue lights, Google Cast or Sonos speakers, see their guides in the [README](../../README.md#documentation).

## 6. Share it with Port OS Cloud

Turn on the device client in `config/portos.toml`:

```toml
[device_client]
enabled = true
```

Share the instance, then start the daemon so it runs at login and holds the connection to Port OS Cloud:

```sh
portos cloud publish live
portos service install
portos cloud status
```

`portos cloud status` shows `"connection": "online"` once the daemon is connected. Port OS Cloud can now reach `live/receiver`, and nothing else. `portos cloud unpublish live` stops sharing it, and `portos cloud unlink` removes the link.

## When something goes wrong

- **`portos` is not found.** Open a new terminal after step 2, so it reads the new `PATH`.
- **The plugin is refused as unsigned.** It was installed from another copy than the `plugins` folder beside the `portos` you run, or from an older archive. Install it again from that folder with `--force`, then run `portos config apply`.
- **The code expired or you declined it.** Nothing was stored. Run `portos cloud link` again for a new code.
- **`"connection"` is `disabled`.** The device client is off; set `[device_client] enabled = true` (step 6).
- **`"connection"` is `offline`.** The computer cannot reach Port OS Cloud right now. It retries on its own, up to a minute apart.
- **`"connection"` is `refused`.** Port OS Cloud did not accept the link, or the same link connected from another computer. Run `portos cloud link` again.

More in [connecting to Port OS Cloud](connect-to-port-os.md#when-something-goes-wrong) and [troubleshooting](troubleshooting.md).
