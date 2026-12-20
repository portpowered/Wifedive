# Run Skydive on a cloud VM

One small Linux VM running Docker, with one `skydive-roborock` container per robot session. The container makes outbound connections only, writes only to its data volume and holds two short-lived access tokens, never a refresh token. Nothing on the VM can renew or spend your sign-ins.

This guide is for the owner's own robot. The design is in `docs/superpowers/specs/2026-12-20-skydive-robot-ux-sessions-and-cloud-design.md`, section 7; the image is described in [`docker/skydive-roborock`](../../docker/skydive-roborock/README.md).

## What is in place today

| Piece | State |
|---|---|
| `portos cloud token --export` | Works: prints the Port OS access token alone. |
| `scripts/skydive-signin.py` | Works: prints the ChatGPT sign-in as two fields. |
| The image | A Dockerfile that builds `skydive-roborock` and runs it as a non-root user with a read-only root. Build it as below and check `--version`. |
| ChatGPT sign-in re-read on a 401 | Works: Skydive re-reads `auth.json` once when the server answers 401. |
| `check`, `--config`, `--portos-token-file`, `--log json`, `SKYDIVE_ROBOROCK_PIN_FILE`, the sign-in exit codes | **Not in the binary yet** (next task). The commands below that use them say so. |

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

When a token expires, the run ends. Inject a fresh one and start it again; Skydive also re-reads `auth.json` once when the server answers 401, so a fresh file written mid-run is picked up. (Write it with `install` again; the new file replaces the old one.) A Port OS token that expires fails as [`TOKEN_EXPIRED`](../reference/errors.md#token_expired), which is not a revoked link.

## 3. Run it

```sh
docker run -d --name robot-kitchen --restart on-failure:3 \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  --cpus 2 --memory 1g \
  -v /run/skydive/portos:/run/secrets/portos:ro -v skydive-data:/data \
  -v /run/skydive/codex:/run/secrets/codex:ro -e CODEX_HOME=/run/secrets/codex \
  -v /etc/skydive/robot.toml:/config/robot.toml:ro \
  skydive-roborock:<tag> --config /config/robot.toml
```

`--config`, and reading the token from `/run/secrets/portos/token`, come with the next task. Until then the binary reads a Port OS link from a home directory (see the image's README).

- Logs go to stdout as JSON lines (`--log json`, next task): timings, states and errors, never bodies, IDs, tokens or audio. `docker logs` is the view.
- Exit codes say why it stopped, so a restart policy does not spin on an expired sign-in: sign-in problems do not restart.
- To update, pull or load a new tag and recreate the container. The data volume keeps the sessions; tokens are injected again for each run.
- A camera PIN saved on the endpoint in Port OS needs nothing here. If none is saved, put it in a file and name it with `SKYDIVE_ROBOROCK_PIN_FILE` (next task); never an argument.

## 4. The validation ladder

Each rung must pass before the next. Rungs 1 to 5 run on the desktop's Docker first, then again on the VM.

| # | Check | Moves the robot? | Passes when |
|---|---|---|---|
| 1 | The image builds and `skydive-roborock --version` runs | no | exit 0, image under 150 MB |
| 2 | `skydive-roborock check`: reads the link, reads the endpoint's bounds, reaches chatgpt.com, gets a public address from STUN, reaches the TURN relay. Prints each round trip. | no | every check OK; the times are logged as a baseline |
| 3 | Scripted simulator run (`--robot sim --no-agent`) | no | the script's moves are carried out |
| 4 | Simulator with the real model, 60 s, the act-fast instructions | no | reaction within 20% of the desktop's (0.55 s) |
| 5 | Robot camera only: start, first picture, end; no moves, no sounds | no | first picture under 20 s, about 10 pictures a second |
| 6 | Supervised robot run: one move line, one macro, Stop mid-move, Go home. You watch. | yes | you confirm the motion; the robot docks; the session is saved |
| 7 | Supervised agent run, 2 minutes, a named session; a second run continues it | yes | the run log shows both runs; the second run knows the first's tasks |

Rungs 6 and 7 need your go-ahead each time. Rung 2 also prints how long the injected ChatGPT token has left, so a long run is not started on a token about to expire.

### Where each rung stands

Only rung 1 can be tried with what exists: build the image, run `--version`, and note the size from `docker image ls`. Rungs 2 to 7 wait for `check`, the config file and the token-file flag.

## Limits

- The Port OS token is the desktop link's own: it can do whatever that link may, until it expires. A token limited to one robot and a short life needs an exchange Port OS does not offer yet.
- An unattended VM needs a sign-in that renews. That is out of scope here: a run lasts as long as its tokens do.
