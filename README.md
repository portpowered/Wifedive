# Port OS Desktop

Port OS Desktop makes this computer, and the devices on its local network, available to Port OS and to the AI assistants you allow. Everything works locally without an account; linking to Port OS Cloud is optional, and you choose what it can reach.

It is one program, `portos`, for Windows, macOS and Linux. It is:

- **a daemon** that runs a worker for each device integration you configure and keeps them running (`portos daemon`, or `portos service install` to start it at login);
- **a command line** to set it up and control devices (`portos devices control "Living room" power turn-off`);
- **a local MCP server** for Codex, Claude Code and other MCP clients (`portos mcp`);
- **an app-server** that another program can embed over stdio (`portos app-server --listen stdio://`);
- **a Port OS Cloud client** that links with a device code and holds the connection Port OS Cloud uses to reach the devices you share.

> **Status (pre-release).** Releases are unsigned pre-releases on [GitHub](https://github.com/portpowered/portos-wifedive/releases), built and tested on Windows, macOS and Linux. The [changelog](CHANGELOG.md) lists what works; the guides say what is not there yet.

## Get started

The [quick start](docs/guides/quick-start.md) installs `portos`, links it to your Port OS account with a device code and shares a device, in six steps:

```sh
portos init                      # create the home
portos cloud link                # prints a code to approve at portoperatingsystem.com
portos plugin install --from <archive>/plugins/rtc-receiver
portos cloud publish live        # share an instance with Port OS Cloud
portos service install           # run the daemon at login
portos cloud status              # "connection": "online"
```

## What it can control

| Plugin | Devices | Ships in the archive |
|---|---|---|
| [Computer use](docs/how-it-works/computer-use.md) | This computer's windows: capture, click, type, scroll (native on Windows) | Yes |
| [RTC receiver](docs/guides/rtc-receiver.md) | This computer as a WebRTC receiver: shows a caller's video and plays its audio | Windows and macOS |
| [Philips Hue](docs/guides/philips-hue.md) | Hue lights | From this repository |
| [Google Cast](docs/guides/google-cast.md) | Chromecasts, Cast TVs and speakers | From this repository |
| [Sonos](docs/guides/sonos.md) | Sonos players | From this repository |
| [Roku](docs/guides/roku.md) | Roku TVs, sticks and soundbars | From this repository |
| [AirPlay](docs/guides/airplay.md) | AirPlay receivers (discovery only) | From this repository |
| [IPP printers](docs/guides/ipp-printer.md) | Network printers (status, and printing once you allow it) | From this repository |

The Python plugins in `plugins/` run with the system Python (3.9 or newer); each guide installs its plugin from this repository.

## Documentation

- **Start:** [quick start](docs/guides/quick-start.md), [getting started in depth](docs/guides/getting-started.md), [installing the archive](docs/guides/install-cli-archive.md) and the [CLI guide](docs/guides/cli.md).
- **Run it:** [as a daemon or service](docs/guides/run-as-daemon.md), [embedded in another program](docs/guides/embed-app-server.md), or [from Codex or Claude Code](docs/guides/local-mcp-codex-claude.md) over local MCP.
- **Port OS Cloud:** [link this computer and choose what to share](docs/guides/connect-to-port-os.md).
- **The droid:** [a voice agent with an avatar](docs/guides/agent-avatar.md) on Windows and macOS, with Codex as its brain.
- **Add a device type:** [add an integration](docs/guides/add-an-integration.md), or [write a plugin in Python](docs/guides/plugin-authoring.md).
- **Keep it running:** [upgrade](docs/guides/upgrade.md), [troubleshoot](docs/guides/troubleshooting.md), and before removing it, read [uninstalling and your data](docs/guides/uninstall-and-data.md).
- **How it works:** [overview](docs/how-it-works/overview.md), [plugins](docs/how-it-works/plugins.md), [configuration](docs/how-it-works/configuration.md), [the cloud connection](docs/how-it-works/cloud-connection.md) and [computer use](docs/how-it-works/computer-use.md).
- **Reference:** [CLI](docs/reference/cli.md), [configuration](docs/reference/config.md), [errors](docs/reference/errors.md), [local API](docs/reference/local-api.md) and [plugin protocol](docs/reference/plugin-protocol.md).

## Building from source

See [CONTRIBUTING.md](CONTRIBUTING.md). In short: `cargo build --workspace && cargo test --workspace`. Testing is described in [docs/development/TESTING.md](docs/development/TESTING.md), and releasing in [docs/development/RELEASING.md](docs/development/RELEASING.md).

## Plans

- [Architecture and delivery plan](docs/architecture-plan.md)
- [Computer-use capability contract](docs/computer-use-contract.md)
- [Engineering test plan](docs/test-plan.md)
- [Release and distribution plan](docs/release-plan.md)
- [Documentation plan](docs/docs-plan.md)
- [Plan validation against the Port OS backend](docs/plan-validation.md)
