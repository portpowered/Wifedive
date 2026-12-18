# Run Port OS as a daemon or a service

`portos` works without anything running in the background: each command starts what it needs and stops again. A daemon keeps your devices connected between commands, so commands are faster and device state stays current. This guide covers the three ways to run one. The [CLI guide](cli.md#daemon-or-one-shot) explains how commands find it.

| Way | Starts | Stops | Good for |
|---|---|---|---|
| In a terminal: `portos daemon` | When you run it | Ctrl-C or `portos stop` | Trying things out, development |
| Per-user service: `portos service install` | At login, and again after a crash | `portos service uninstall` | A computer you use every day; a Raspberry Pi with lingering enabled |
| Installed service (Debian or macOS package, installers) | At boot | The OS service manager | Linux servers and Raspberry Pi (`.deb`); Macs (`.pkg`); desktop app customers (the app arrives with M4; the per-user MSI starts the daemon through the [tray launcher](cli.md#the-tray-launcher-portos-tray) at sign-in) |

All three run the same runtime on the same home, so you can move between them without losing configuration, plugin secrets, the installation identity or the Port OS Cloud link. Only one can own a home at a time: stop one before starting another.

## In a terminal

```sh
portos daemon                    # logs to this terminal; Ctrl-C stops it
portos stop                      # from another terminal
```

While it runs, the daemon applies valid changes to `config/` within about a second.

If this computer is [linked to Port OS Cloud](connect-to-port-os.md) and `[device_client] enabled = true`, the daemon also holds the connection Port OS Cloud uses to reach your shared devices. Commands run without a daemon never open it.

## As a per-user service

`portos service install` registers `portos daemon` for the current home with your operating system's service manager, using the `portos` binary you ran it with:

- **Linux:** a systemd user unit, `~/.config/systemd/user/portos.service`, enabled and started with `systemctl --user`.
- **macOS:** a launchd LaunchAgent, `~/Library/LaunchAgents/com.portoperatingsystem.portos.plist`, loaded with `launchctl`.
- **Windows:** a Task Scheduler logon task, `PortOS\daemon`, created with `schtasks` from `<home>\service\portos-task.xml` (see below).

See what it would do first; this changes nothing:

```sh
portos service install --dry-run
```

Then install it. Stop a daemon you started in a terminal first, or the command exits with code 5:

```sh
portos stop
portos service install
portos status                    # the daemon now answers
```

The service starts again after a crash. A Linux user service runs while you are logged in; to keep it running at boot without a login, for example on a Raspberry Pi, run `loginctl enable-linger` once.

If you move the `portos` binary or want the service to use another home, run `portos service install` again from the new binary, with `--home` if needed; it rewrites the definition.

To remove the service:

```sh
portos service uninstall
```

This stops the daemon and removes the service definition. The home and everything in it are kept; see [uninstalling and your data](uninstall-and-data.md).

On Windows, `portos service install` registers a Task Scheduler task, `PortOS\daemon`, that starts the daemon when you log in, as you and without administrator rights. It runs through `portosw.exe`, which came in the archive beside `portos.exe`, so no console window opens, and restarts it a minute after a crash. The task definition is `<home>\service\portos-task.xml`. `portos service uninstall` stops the daemon and deletes the task. A system service that runs without anyone logged in comes with the Port OS installer (M4).

## From the Debian package (Linux)

The `portos` Debian package (`portos_<version>_<arch>.deb`, amd64 and arm64) installs `/usr/bin/portos` and a system service, `portos.service`, that runs at boot without anyone logged in. Release builds do not publish it yet; the signed APT repository comes with Release 2.

```sh
sudo apt install ./portos_0.1.0_amd64.deb
systemctl status portos
```

Installing it:

- creates a system user and group, `portos`, with no login shell;
- creates the home `/var/lib/portos`, the configuration directory `/etc/portos` and the cache `/var/cache/portos`, each readable only by `portos` (mode 0750), writes the home's `layout.toml` that points at the other two, and runs `portos init` as that user;
- enables and starts `portos.service`, which runs `portos daemon --home /var/lib/portos` as `portos` and restarts it after a crash. An upgrade restarts it on the new version and keeps all three.

Edit the configuration in `/etc/portos` (`portos.toml` and `instances.d/`) as `portos`, for example with `sudo -u portos portos --home /var/lib/portos config apply` after a change.

The computer-use plugin comes in `/usr/lib/portos/plugins/computer-use`. Run commands as the service user, on its home:

```sh
sudo -u portos portos --home /var/lib/portos status
sudo -u portos portos --home /var/lib/portos plugin install --from /usr/lib/portos/plugins/computer-use
```

The service uses its own home, so a per-user service from `portos service install` on the same computer is a separate installation. Stop the system service with `sudo systemctl stop portos`; removing the package is covered in [uninstalling and your data](uninstall-and-data.md#remove-the-program).

## From the macOS package

The macOS package (`portos-<version>-macos-<arch>.pkg`) installs `/usr/local/bin/portos` and a LaunchDaemon, `com.portoperatingsystem.portos.daemon`, that runs at boot without anyone logged in. Release builds do not publish it yet, and it is not signed or notarized, so Gatekeeper will warn about it.

```sh
sudo installer -pkg portos-0.1.0-macos-arm64.pkg -target /
sudo launchctl print system/com.portoperatingsystem.portos.daemon
```

Installing it:

- creates a hidden system user and group, `_portos`, with no login shell;
- creates the home `/Library/Application Support/PortOS`, readable only by `_portos` (mode 0750), and runs `portos init` on it as that user;
- starts the LaunchDaemon, which runs `portos daemon` on that home as `_portos` and restarts it after a crash. An upgrade stops it, replaces the program and starts it again, keeping the home.

The computer-use plugin comes in `/usr/local/lib/portos/plugins/computer-use`. Run commands as the service user, on its home:

```sh
sudo -u _portos portos --home "/Library/Application Support/PortOS" status
sudo -u _portos portos --home "/Library/Application Support/PortOS" plugin install --from /usr/local/lib/portos/plugins/computer-use
```

As with the Debian package, a per-user service from `portos service install` is a separate installation. Update the program by installing a newer package: `portos update` refuses an installed copy and says so. Removing the package is covered in [uninstalling and your data](uninstall-and-data.md#remove-the-program).

## Logs

Every daemon writes `<home>/logs/daemon.log`, with rotated backups. The app-server writes `<home>/logs/app-server.log`.

| How it runs | Where stderr also goes |
|---|---|
| In a terminal | The terminal (stderr) |
| Linux user service | The journal: `journalctl --user -u portos` |
| Linux system service (`.deb`) | The journal: `journalctl -u portos` |
| macOS system daemon (`.pkg`) | `/Library/Logs/PortOS/daemon.log` |
| macOS LaunchAgent | The daemon's rotating file is the log to read. |
| Windows logon task | The daemon's rotating file is the log to read. |

On macOS, the daemon detects older LaunchAgents that redirect stderr into `daemon.log` and writes each event once. The next `portos service install` or self-update saves the replacement definition before unloading and reloading the job. If writing the replacement fails, the existing job keeps running.

Set the level with `log_level` under `[daemon]` in `config/portos.toml`, or with the `PORTOS_LOG` environment variable, as described in [the CLI guide](cli.md#logs).

## Check it

`portos status` shows whether a daemon answers and which instances are running. `portos doctor` checks the configuration, secrets, identity and cloud link, and whether a daemon is running.
