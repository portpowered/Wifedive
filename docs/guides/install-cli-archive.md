# Install the `portos` archive

The standalone archive is one folder that includes `portos`, [`wifedive`](wifedive-quickstart.md) and the bundled computer-use plugin. You install it for your own account, in a folder you own, without administrator rights, and it updates itself with `portos update`. If you want Port OS to run at boot as a system service instead, use a package; see [running as a daemon or service](run-as-daemon.md).

> **Status (pre-release).** Archives are published as pre-releases on [GitHub](https://github.com/portpowered/portos-wifedive/releases), or you build one yourself, as below. They are not signed: macOS archives are not notarized and Windows binaries carry no Authenticode signature. Each archive has a SHA-256 checksum in `SHA256SUMS`, and nothing more. The [changelog](../../CHANGELOG.md) and the [release plan](../release-plan.md#6-artifacts-per-release) describe what exists so far.

## What is in the archive

The archive is named `portos-<version>-<platform>.zip` on Windows and `portos-<version>-<platform>.tar.gz` elsewhere. `<platform>` is one of `windows-x64`, `macos-arm64`, `macos-x64`, `linux-amd64` or `linux-arm64`.

It holds one folder with the same name as the archive:

| Path | What it is |
|---|---|
| `portos` (`portos.exe` on Windows) | The daemon, the CLI, the embedded app-server and the local MCP server |
| `wifedive` (`wifedive.exe` on Windows) | Application controller and session CLI |
| `WIFEDIVE.md` | [Wifedive quickstart](wifedive-quickstart.md) |
| `portos-mac-backend` (macOS only) | Window control helper for `wifedive computer-use` |
| `portosw.exe` (Windows only) | Runs the daemon without a console window, for the logon task that `portos service install` creates |
| `plugins/computer-use/` | The bundled computer-use plugin (`plugin.toml`, `config.schema.json` and `bin/portos-computer-use-worker`), ready for `portos plugin install --from` |
| `plugins/rtc-receiver/` (Windows and macOS) | The [RTC receiver](rtc-receiver.md) plugin, laid out the same way |
| `plugins/agent/` (Windows and macOS) | The agent plugin, laid out the same way, with its avatar window `bin/portos-avatar` beside its worker `bin/portos-agent-worker`, and the droid's own Codex: OpenAI's `bin/codex` and `bin/codex-code-mode-host` (the version pinned in `codex.release`), with Codex's licence and notice in `licenses/codex/`. Codex makes the archive about 135–155 MB larger to download and 340–450 MB larger unpacked |
| `portos-tray` (Windows and macOS) | [The tray launcher](cli.md#the-tray-launcher-portos-tray) |
| `agents/` (Windows and macOS) | The characters of the agents the tray offers: VRM models (`<id>/model.vrm`) and character packs (`<id>/character.json` and its files, such as Claudia's), and their licences in `NOTICE.md` |
| `README.md` | The project README, and any `LICENSE` file the repository has |

Keep these files together. `portos update` updates both CLIs, the quickstart, `plugins/`, the tray on Windows and macOS, and the platform helper together, and the Windows logon task looks for `portosw.exe` beside `portos.exe`.

## Build the archive

Build on the system you want to install on; the script packages only that system's build. You need the Rust toolchain and Python 3 (see [CONTRIBUTING.md](../../CONTRIBUTING.md)).

```sh
sh scripts/build_wifedive.sh release --workspace
python scripts/package.py
```

This writes the archive to `dist/` and adds its line to `dist/SHA256SUMS`. On Windows and macOS it first downloads the Codex release pinned in `codex.release` from GitHub, checks each file against the SHA-256 there, and keeps it in `target/codex/` for the next run (`--codex-cache <DIR>` puts it elsewhere); a download that does not match stops the build. `python scripts/package.py --verify dist` checks every archive in `dist` against that file.

## Check the archive

Check the archive against `SHA256SUMS` before you unpack it. Keep both files in the same folder.

On Linux:

```sh
grep ' portos-<version>-<platform>.tar.gz$' SHA256SUMS | sha256sum --check
```

On macOS:

```sh
grep ' portos-<version>-<platform>.tar.gz$' SHA256SUMS | shasum -a 256 --check
```

Both print `portos-<version>-<platform>.tar.gz: OK`.

On Windows, in PowerShell:

```powershell
$archive = "portos-<version>-windows-x64.zip"
$expected = (Select-String -Path SHA256SUMS -Pattern $archive -SimpleMatch).Line.Split(" ")[0]
(Get-FileHash $archive -Algorithm SHA256).Hash -eq $expected
```

This prints `True`.

If the check fails, do not unpack the archive: it is damaged or is not the file `SHA256SUMS` describes. Get both files again. A checksum shows that the file arrived intact; it does not show who made it.

## Unpack it

Unpack the archive into a folder you own, then rename the folder so its name has no version in it. `portos update` replaces files in that folder, so after an update a versioned name would be wrong. Do not unpack it inside the Port OS home.

On Linux and macOS:

```sh
mkdir -p ~/.local/opt
tar -xzf portos-<version>-<platform>.tar.gz -C ~/.local/opt
mv ~/.local/opt/portos-<version>-<platform> ~/.local/opt/portos
```

On Windows, in PowerShell:

```powershell
Expand-Archive portos-<version>-windows-x64.zip -DestinationPath "$env:LOCALAPPDATA\Programs"
Rename-Item "$env:LOCALAPPDATA\Programs\portos-<version>-windows-x64" portos
```

The rest of this guide uses these folders. Any folder you can write to works.

## Put `portos` on your PATH

Add the folder itself to your `PATH`. Do not copy `portos` somewhere else: an update replaces the files beside the binary that runs.

On Linux, add this line to `~/.profile`; on macOS, to `~/.zprofile`:

```sh
export PATH="$HOME/.local/opt/portos:$PATH"
```

On Windows, add the folder to your user `PATH` in PowerShell. This needs no administrator rights:

```powershell
$dir = "$env:LOCALAPPDATA\Programs\portos"
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$dir", "User")
```

Open a new terminal, then check that it is found:

```sh
portos --version
```

## First run

Create the home and check the installation:

```sh
portos init
portos doctor
```

`portos init` creates the home and a default `config/portos.toml`. It is safe to run again. `portos doctor` checks the configuration, the installation identity, secrets, installed plugins, whether a daemon is running and the Port OS Cloud link, without using the network. Each line says `ok`, `warn` or `fail`; on a new home it ends with `No problems found.`

The home is in the per-user default location:

| System | Home |
|---|---|
| Windows | `%LOCALAPPDATA%\PortOS` |
| macOS | `~/Library/Application Support/PortOS` |
| Linux | `~/.local/share/portos` |

`--home <DIR>` or the `PORTOS_HOME` environment variable chooses another one. `portos status` shows the home in use. What the home holds is described in [the CLI guide](cli.md#the-home-directory) and [uninstalling and your data](uninstall-and-data.md#what-the-home-holds).

## Add the bundled plugin

Install the computer-use plugin from the archive:

```sh
portos plugin install --from ~/.local/opt/portos/plugins/computer-use
```

On Windows the folder is `$env:LOCALAPPDATA\Programs\portos\plugins\computer-use`. The Windows and macOS archives also have the RTC receiver, in `plugins/rtc-receiver` beside it; the [RTC receiver guide](rtc-receiver.md) sets it up.

The plugin in the archive is unsigned, but it loads as it is: its files are the same as the copy bundled with the `portos` beside it, which the runtime trusts like the binary (see [plugin signatures](cli.md#plugin-signatures)). After [`portos update`](upgrade.md) replaces the bundled plugins, install it again from the folder; until then the older copy in your home loads only with `allow_unsigned = true` under `[plugins]` in `config/portos.toml`.

Then create an instance as in the [quickstart](cli.md#quickstart-from-nothing-to-a-controllable-device). On Windows its `native` backend controls the real windows of the programs you allow; on macOS and Linux only the `fake` backend for testing exists so far.

## Next steps

- Keep a daemon running at login: [running as a daemon or service](run-as-daemon.md#as-a-per-user-service). On Windows this uses `portosw.exe` from the archive.
- Update later: [upgrading Port OS](upgrade.md).
- Something does not work: [troubleshooting](troubleshooting.md).
- Remove it again: [uninstalling and your data](uninstall-and-data.md#remove-the-program).
