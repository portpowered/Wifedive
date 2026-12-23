# Run Skydive on a cloud VM

One small Linux VM (Azure, West US 2: see the [platform plan](../skydive-platform-plan.md#6-decide-when-to-use-azure)) running Docker, with one `skydive-roborock` container per robot session. The container makes outbound connections only, writes only to its data volume and holds two short-lived access tokens, never a refresh token. Nothing on the VM can renew or spend your sign-ins.

This guide is for the owner's own robot. The design is in `docs/superpowers/specs/2026-12-20-skydive-robot-ux-sessions-and-cloud-design.md`, section 7; the image is described in [`docker/skydive-roborock`](../../docker/skydive-roborock/README.md).

## What is in place today

| Piece | State |
|---|---|
| `portos cloud token --export` | Works: prints the Port OS access token alone. |
| `scripts/skydive-signin.py` | Works: prints the ChatGPT sign-in as two fields. |
| The image | A Dockerfile that builds `skydive-roborock` and runs it as a non-root user with a read-only root. Build it as below and check `--version`. |
| ChatGPT sign-in re-read on a 401 | Works: Skydive re-reads `auth.json` once when the server answers 401. |
| `check`, `--config`, `--portos-token-file`, `--log json`, `SKYDIVE_ROBOROCK_PIN_FILE`, the exit codes | Work: see [Checks, settings and exit codes](skydive-library.md#checks-settings-and-exit-codes). |
| `join` and `answer`: talk to the run and watch its panel from the desktop | Work against a fake relay and a fake `ssh` on loopback; not yet run against a real relay or VM. See [Talk to the run from your desktop](#talk-to-the-run-from-your-desktop). |

## 1. Build the image

On the desktop, from the repository root:

```sh
docker build -f docker/skydive-roborock/Dockerfile -t skydive-roborock:dev .
docker run --rm skydive-roborock:dev --version
docker image ls skydive-roborock:dev
```

The image is never pushed anywhere by these steps. To use it on the VM, load it there (`docker save | ssh vm docker load`) or build it on the VM.

## 2. Inject the two secrets

Both are made on your desktop for each run and copied to the VM as files. They are never an argument, an environment variable, a log line or part of the image.

**Port OS.** `portos cloud token --export` prints the access token of this computer's Port OS link, alone, on one line, refreshing it first when it has under 10 minutes left. Its lifetime is whatever Port OS gives it.

The container runs as UID 10001, so the files must belong to it. Make the directories once on the VM, then write each file as that user:

```sh
ssh vm 'sudo install -d -o 10001 -g 10001 -m 0700 /run/skydive /run/skydive/portos /run/skydive/codex'
portos cloud token --export | ssh vm 'sudo install -o 10001 -g 10001 -m 0400 /dev/stdin /run/skydive/portos/token'
```

**ChatGPT.** `scripts/skydive-signin.py` reads Codex's `auth.json` (`$CODEX_HOME/auth.json`, else `~/.codex/auth.json`) and prints `{"access_token": ..., "account_id": ...}` and nothing else. The refresh token is left out, so the desktop's Codex stays its only holder.

```sh
python scripts/skydive-signin.py | ssh vm 'sudo install -o 10001 -g 10001 -m 0400 /dev/stdin /run/skydive/codex/auth.json'
```

Use a tmpfs such as `/run` on the VM, so the files vanish at reboot. If the script exits with 2, it says what is missing on stderr: sign in with Codex on the desktop first.

When a token expires, the run ends. Inject a fresh one and start it again. (Write it with `install` again, or re-run `scripts/skydive-vm.py secrets`; the new file replaces the old one.) Both files are read again while a run goes on, so a fresh one written mid-run is used: the Port OS token on its next message, `auth.json` once the server answers 401.

A run on an injected Port OS token stops itself 90 s before the token expires, unless a fresh one was written over it: it halts the robot and ends remote control while Port OS still takes the token, saves the session with end reason `token_expired` and exits 11 with [`TOKEN_EXPIRED`](../reference/errors.md#token_expired), which is not a revoked link. It says at start how long the token lets it run. A token with under 90 s left is refused before anything starts. Nothing on the VM renews a token: `portos cloud token --export` on the desktop hands out a fresh one only when the current one has under 10 minutes left.

## 3. Run it

Run the container under systemd with Docker's own restart off (`--restart no`), so systemd decides from the exit code whether a restart can help. `/etc/systemd/system/skydive-robot-kitchen.service` on the VM:

```ini
[Unit]
Description=Skydive robot session (kitchen)
After=docker.service
Requires=docker.service

[Service]
ExecStart=/usr/bin/docker run --rm --name robot-kitchen --restart no \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  --cpus 2 --memory 1g \
  -v /run/skydive/portos:/run/secrets/portos:ro -v skydive-data:/data \
  -v /run/skydive/codex:/run/secrets/codex:ro -e CODEX_HOME=/run/secrets/codex \
  -v /etc/skydive/robot.toml:/config/robot.toml:ro \
  skydive-roborock:<tag> --config /config/robot.toml --log json
ExecStop=/usr/bin/docker stop robot-kitchen
Restart=on-failure
RestartSec=10
# Usage, config, outcome unknown, not signed in, link revoked and the session errors: a restart
# cannot help (and after 6, look at the robot first).
RestartPreventExitStatus=2 3 6 11 12 13 14 15

[Install]
WantedBy=multi-user.target
```

`docker run` without `-d` exits with the container's code, which is what systemd sees. Start it with `sudo systemctl daemon-reload && sudo systemctl start skydive-robot-kitchen`; `journalctl -u skydive-robot-kitchen` shows the JSON lines.

`/etc/skydive/robot.toml` on the VM holds the run's settings; the paths are the container's:

```toml
robot = "portos"
endpoint = "me/ep/..."
session = "kitchen-tour"
store = "/data/sessions"
portos_token_file = "/run/secrets/portos/token"
codex_auth = "/run/secrets/codex/auth.json"
log = "json"
```

- Logs go to stdout as JSON lines: timings, states and errors, never bodies, IDs, tokens or audio. The command passes `--log json` as well as the file's `log = "json"`, so a `robot.toml` that cannot be read is still reported as a JSON line.
- Exit codes say why it stopped ([the tables](skydive-library.md#checks-settings-and-exit-codes)). An expired or refused sign-in exits 11 (a revoked link 12) at start, before anything is sent, and nothing retries inside the run.
- To update, load a new tag, change `<tag>` in the unit and restart it. The data volume keeps the sessions; tokens are injected again for each run.
- A camera PIN saved on the endpoint in Port OS needs nothing here. If none is saved, put it in a file, mount it read-only and name it with `pin_file` in `robot.toml` (or `-e SKYDIVE_ROBOROCK_PIN_FILE=/run/secrets/pin/pin`); never an argument.

**Without systemd.** Docker's own policy is simpler but cannot tell the codes apart: `docker run -d --restart on-failure:3 ...` (the same flags and arguments as above) restarts on any non-zero exit. An expired token then costs three quick offline exits before the container stays down, and an outcome-unknown exit (6) is restarted without anyone looking at the robot. A crashed container (killed from outside) restarts and its run continues the named session; `docker stop` ends the run cleanly (exit 0, end reason `user_stop`) and the policy leaves it stopped. `scripts/skydive-vm.py trial az3-restart` checks both.

### Talk to the run from your desktop

A container runs in one of two modes:

- **Unattended (above):** the container is the run. systemd or Docker's restart policy and the
  exit codes decide what happens when it stops.
- **Attended, through `join`:** the container is idle (`skydive-roborock:<tag> idle`, the same
  mounts and limits). `skydive-roborock join` on your desktop starts the run in it with
  `docker exec` over SSH, then sends your microphone to it and shows you its panel, through a TURN
  relay ([the details](skydive-library.md#talking-to-a-run-far-away-join-and-answer)). The run
  lives as long as the SSH session: it ends when `join` leaves or the connection is lost, and its
  exit code goes back to `join`, not to a restart policy. `docker stop` on the container passes
  the stop to the runs in it, which halt the robot and save their sessions before it goes
  (`join` exits 0); give it `--stop-timeout 30` so Docker does not kill them first.

You cannot yet `join` an unattended run that is already going: that would need a local IPC into
the run. For an attended run, start the container with `idle` instead of the run, and mount the
relay's credentials next to the tokens:

```sh
ssh vm 'sudo install -d -o 10001 -g 10001 -m 0700 /run/skydive/turn'
ssh vm 'sudo install -o 10001 -g 10001 -m 0400 /dev/stdin /run/skydive/turn/turn.json' < turn.json
ssh vm docker run -d --rm --name robot-kitchen --stop-timeout 30 \
  --read-only --cap-drop ALL --security-opt no-new-privileges --cpus 2 --memory 1g \
  -v /run/skydive/portos:/run/secrets/portos:ro -v skydive-data:/data \
  -v /run/skydive/codex:/run/secrets/codex:ro -e CODEX_HOME=/run/secrets/codex \
  -v /run/skydive/turn:/run/secrets/turn:ro \
  -v /etc/skydive/robot.toml:/config/robot.toml:ro \
  skydive-roborock:<tag> idle
skydive-roborock --turn relay.example.net:3478 --turn-credentials turn.json \
  join vm --container robot-kitchen -- --config /config/robot.toml --log json
```

To have the idle container come back after a VM reboot, start it with `--restart unless-stopped`
instead of `--rm`. The secrets live on tmpfs, so inject them again (`secrets`) before the next
`join`.

`turn.json` is `{"username": "...", "password": "..."}` from your relay. The VM's `robot.toml`
names the relay for its side:

```toml
robot = "portos"
endpoint = "me/ep/..."
session = "kitchen-tour"
store = "/data/sessions"
portos_token_file = "/run/secrets/portos/token"
codex_auth = "/run/secrets/codex/auth.json"
turn = "relay.example.net:3478"
turn_credentials = "/run/secrets/turn/turn.json"
log = "json"
```

- **SSH must not prompt.** `join` runs OpenSSH with `BatchMode=yes`, so use key authentication
  (ssh-agent or a key without a passphrase) and accept the VM's host key once beforehand with a
  plain `ssh vm`. A prompt would fail at once rather than hang.
- **The far run's lines and exit code come back.** Its log lines show on your desktop, and its
  exit code decides `join`'s: a failure ends `join` with `RELAY_REMOTE_FAILED`.
- **Ctrl-C reaches only `join`** (SSH runs in its own process group). Ctrl-C, closing the window
  or `--seconds` closes the pipe. The run then stops as it does on Ctrl-C (robot stopped, remote
  control off, the session saved), and `join` exits 0 when the run exits 0.
- **A dropped network stops the run too**, two ways:
  - `join` gives OpenSSH `ServerAliveInterval=5` and `ServerAliveCountMax=3`, so a dead connection
    ends `join`'s side of SSH within about 15 s. That alone does not reach the VM: sshd there may
    not notice for a long time.
  - The far run watches the relay for packets from you. WebRTC's own checks flow every few
    seconds, so staying silent does not count. The run stops itself in two cases:
    - nothing has come for 10 s after connecting: `relay` warning `nothing from the owner through
      the relay for 10 s: stopping the run`, session end reason `relay_lost`;
    - media has not connected 30 s after it wrote its answer line: `no media from the owner
      through the relay within 30 s: stopping the run`, end reason `relay_not_connected`.

    Its last line names that reason, so on your side `join` ends with `RELAY_LOST` or
    `RELAY_NOT_CONNECTED` even when the run ends before `join`'s own watch notices.
- **Do not `join` a container that already runs the robot** under systemd as in section 3. That
  would start a second run on the same robot and session, and the session lock refuses it.
- **The media goes through the relay only**; the container still listens on no port.
- **The relay credentials are static.** `turn.json` holds long-term credentials. Per-session TURN
  credentials, like the ones Port OS hands out for the robot's camera relay, are not supported yet,
  so keep the file as private as the tokens.

### A relay on the VM

`join` needs a TURN relay both sides can reach. The VM can run its own: coturn, with the relay's
addresses on the VM's private network, so the two allocations talk to each other inside the VM and
only UDP 3478 is open, to the owner's address:

```sh
ssh vm 'sudo apt-get install -y coturn'
```

`/etc/turnserver.conf` (owner `root:turnserver`, mode 0640; the password is the one in `turn.json`):

```ini
listening-port=3478
listening-ip=<private address>
listening-ip=172.17.0.1
relay-ip=<private address>
min-port=49160
max-port=49200
lt-cred-mech
realm=skydive
user=skydive:<password>
fingerprint
no-tls
no-dtls
no-tcp-relay
no-cli
allowed-peer-ip=<private address>
denied-peer-ip=0.0.0.0-9.255.255.255
denied-peer-ip=11.0.0.0-255.255.255.255
```

The private address is the VM's own (`10.0.0.4` on a default Azure network); `172.17.0.1` is the
Docker bridge, where the container reaches the relay. The peer rules let only the relay's own
allocations be peers. coturn takes no comment at the end of a line.

Then start it and open UDP 3478 to your address only:

```sh
ssh vm 'sudo systemctl enable --now coturn'
az network nsg rule create -g <group> --nsg-name <vm>NSG -n turn-from-owner --priority 1010 \
  --access Allow --protocol Udp --direction Inbound --source-address-prefixes <your address>/32 \
  --destination-port-ranges 3478
```

The desktop names the VM's public address (`--turn <public address>:3478`); the VM's `robot.toml`
names the private one (`turn = "<private address>:3478"`). [`scripts/skydive-vm.py`](../../scripts/skydive-vm.py)
does the rest from the desktop: `secrets` (the Port OS token, the ChatGPT sign-in and `turn.json`),
`up` (the idle container), `check`, `join` and `down`. `trial` runs the named, repeatable checks of
the [Azure tests](../development/skydive-azure-tests.md) and the
[resource tests](../development/skydive-resource-tests.md) and prints redacted results (no address,
ID or token): `trial all`, or names such as `az2-relay-lost`, `az3-expiry` or `resources`. Every
trial that drives uses `--robot sim`; the real robot is opened only `--stationary`.

## 4. The validation ladder

Each rung must pass before the next. Rungs 1 to 5 run on the desktop's Docker first, then again on the VM.

| # | Check | Moves the robot? | Passes when |
|---|---|---|---|
| 1 | The image builds and `skydive-roborock --version` runs | no | exit 0, image under 150 MB |
| 2 | `skydive-roborock check --config /config/robot.toml`: reads the token file, reads the endpoint's bounds, reaches chatgpt.com, gets a public address from STUN, reaches the TURN relay (when `turn` names one). Prints each round trip. | no | every check OK; the times are logged as a baseline |
| 3 | Scripted simulator run (`--robot sim --no-agent`) | no | the script's moves are carried out |
| 4 | Simulator with the real model, 60 s, the act-fast instructions | no | reaction within 20% of the desktop's (0.55 s) |
| 5 | Robot camera only (`--stationary`, or `stationary = true` in `robot.toml`): start, first picture, end. Remote control is never started, and every move and sound is refused. | no | first picture under 20 s, about 10 pictures a second; the run's messages are the camera's only |
| 6 | Supervised robot run: one move line, one macro, Stop mid-move, Go home. You watch. | yes | you confirm the motion; the robot docks; the session is saved |
| 7 | Supervised agent run, 2 minutes, a named session; a second run continues it | yes | the run log shows both runs; the second run knows the first's tasks |

Rungs 6 and 7 need your go-ahead each time. Rung 2 also prints how long the injected ChatGPT token has left, so a long run is not started on a token about to expire.

### Where each rung stands

Everything rungs 1 to 7 need is in the binary. `check`, the config file, the token file, JSON logs and the exit codes are tested against fakes on loopback.

First run on a VM, 2026-12-22: Azure `Standard_D2as_v5` (2 AMD vCPUs, 8 GB, not burstable) in West US 2, Ubuntu 24.04, Docker 29, SSH open to the owner's address only. The image was built on the VM from the committed tree (`e17ea010`), since the desktop's Docker was not running.

| Rung | Result on the VM |
|---|---|
| 1 | Built in 11 min on the VM; `--version` prints `skydive-roborock 0.8.3`. 40.4 MB of content, 156 MB on disk: over the 150 MB target. |
| 1, smaller image | 2026-12-22, built on the same Azure VM from the distroless base (`docker/skydive-roborock/Dockerfile`): 18 MB of content, 66.3 MB on disk, under the 150 MB target. The scripted simulator run (rung 3) and `--version` pass on it with `--network none --read-only --cap-drop ALL`; `scripts/skydive-roborock-smoke.sh` does that and checks the size, and CI runs it on main. |
| 2 | Every check OK: robot endpoint 108–124 ms (147 ms from the owner's desktop), chatgpt.com 7–8 ms (14 ms), STUN 12–51 ms, and the TURN relay on the VM itself 0–1 ms ([below](#a-relay-on-the-vm)). |
| 3 | The scripted simulator run carried out 6 of 6 moves with networking off and exited 0 in 8.3 s. |
| 4 | Through `join` from the owner's desktop and the relay, 60 s, the default instructions: the model carried out 27 of 27 moves; reaction 410–620 ms (model 383–590 ms, network 25 ms, Skydive 0–2 ms), against 0.55 s on the desktop. 1,830 pictures reached the desktop; the run ended with `user_stop` and `join` exited 0. |
| 5 | `--stationary` on the 66 MB image (`fab32cb1`), the real robot's camera only: three 20 s runs with `--no-agent` exited 0 and refused every scripted move without a message to the robot. Then 40 s through `join` with the model: 951 pictures sent to the model and 982 received on the owner's desktop through the relay, camera round trip 125 ms, network 24 ms; the model sent no action, no `remote-control` or sound message went out, and `join` exited 0. |
| 6 | 2026-12-23, with the owner's go-ahead, image `bb0afe24`, through `join` and the relay, `--no-agent` with a script (one move line, the macro `@wiggle` from `--macros`, a 5 s move cut by Stop, Go home). The robot left its dock and was under remote control 20.2 s after start. The line `F0.3 L90 R90` took 5.3 s and the macro 1.7 s. Stop ended `F1.5` 735 ms into its 5 s. Go home sent no stop, and the robot was charging on its dock a minute later. Both sessions saved (`script_done`). The first try failed before any move: `start-session` came back `OUTCOME_UNKNOWN` after 24 s (Port OS gave up, not our 45 s limit), the run exited 6, and the retry a minute later passed. |
| 7 | 2026-12-23, the model with `--instructions @file`, 120 s each, session `rung7` (`--record`). Run 1: two small moves (forward 0.1 m, a 23° turn), then Go home; it saved the task "Survey near dock", done. Run 2, the same session: the server refused the saved history, so the call started again with the 2 tasks and the note and without the 198 items of conversation (the designed fallback). The model added and finished "Inspect dock and return" (one 11° turn), but did not go home, so the run ended with the robot stopped off the dock; `return-to-dock` sent from Port OS docked it. Reaction 1.8 s in run 1 and 0.38 s in run 2. `sessions show rung7` lists both runs and the three tasks. |
| Stops (AZ-2) | 2026-12-23, image `bb0afe24` with `idle`: `join` from the Windows desktop through coturn, far run `--robot sim`. `join --seconds`, Ctrl-Break and the far run's `--seconds` each ended both sides with `join` 0 and `user_stop`; coturn stopped mid-call gave `RELAY_LOST` (exit 1) here and `relay_lost` in the far session; `docker stop` on the container gave `idle` 0, `user_stop` and `join` 0 ([details](../development/skydive-azure-tests.md#az-2-stop-cases)). |
| Tokens and restarts (AZ-3) | A camera-only run stopped itself 90 s before its token's end (exit 11, `TOKEN_EXPIRED`, `token_expired` saved); re-running `secrets` handed the next run a fresh token; volume files all uid 10001, secret mounts read-only; `--restart on-failure:3` restarted a killed run into the same session, and `docker stop` ended it cleanly ([details](../development/skydive-azure-tests.md#az-3)). |
| Resources | 60 s simulator runs: the container used 38 MiB and 11.3 ms of CPU per picture delivered through `join`, the desktop's `join` 27 MiB and 1.2 ms per picture; without `join`, 9.1 CPU s in the container against 8.2 s natively on the desktop ([details](../development/skydive-resource-tests.md#measured-2026-12-23)). |

The installed `portos` must be one with `portos cloud token`; an older install says `unrecognized subcommand 'token'`.

## Limits

- The Port OS token is the desktop link's own: it can do whatever that link may, until it expires. A token limited to one robot and a short life needs an exchange Port OS does not offer yet.
- An unattended VM needs a sign-in that renews. That is out of scope here: a run lasts as long as its tokens do.
