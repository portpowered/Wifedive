# skydive-roborock in Docker

The model drives the owner's Roborock through its camera: Port OS Cloud carries the moves and the
camera session, OpenAI carries the call. The container makes outbound connections only.

## Build

From the repository root:

```sh
docker build -f docker/skydive-roborock/Dockerfile -t skydive-roborock .
```

## Run

Two things are mounted, never baked in:

- **The Port OS link:** the `private/cloud` directory of this computer's Port OS home (made by
  `portos cloud link`; the home is `%LOCALAPPDATA%\PortOS` on Windows, `~/.local/share/portos` on
  Linux). Mount the directory **read-write**: a token refresh rewrites `grant.json`, and the
  desktop runtime and the container share it, each picking up the other's refreshed grant. Do not
  mount a copy; a copy's refresh token goes stale as soon as either side refreshes.
- **Codex's sign-in:** `auth.json` from `~/.codex`, read-only.

```sh
docker run --rm -it \
  -v "$HOME/.local/share/portos/private/cloud:/portos/private/cloud" \
  -v "$HOME/.codex/auth.json:/codex/auth.json:ro" \
  -e SKYDIVE_ROBOROCK_PIN \
  skydive-roborock --robot portos --endpoint <endpoint-id> \
    --instructions "Look around and drive to the kitchen."
```

- `--endpoint` takes `me/ep/...` as Port OS shows it, a UUID or the full ID.
- `--route <route-id>` picks one of the endpoint's routes; without it Port OS picks.
- A PIN saved on the endpoint in Port OS needs nothing here. Only when none is saved, the
  camera's PIN comes from `SKYDIVE_ROBOROCK_PIN` (or `--pin`,
  which other users of the machine can see in the process list).
- `--record /rec` with a mounted `/rec` keeps the camera, what the model saw and the timeline;
  without it nothing is written.
- `docker stop` (`SIGTERM`) stops cleanly: the call ends, no new move is sent, remote control
  ends and the camera session disconnects. The robot stays where it is.
- On Linux, if the mounted link is not writable by the container's user (UID 10001), add
  `--user "$(id -u):$(id -g)"`.

The camera offer carries the container's public address from STUN (`--stun`, by default
`stun.l.google.com:19302`), because the robot's side has no trickle ICE. If no STUN server
answers, the robot may not reach the camera.
