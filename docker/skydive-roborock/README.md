# skydive-roborock in Docker

The model drives the owner's Roborock through its camera: Port OS Cloud carries the moves and the
camera session, OpenAI carries the call. The container makes outbound connections only.

The deployment on a cloud VM, with the injected tokens and the validation ladder, is in
[`docs/guides/skydive-cloud-vm.md`](../../docs/guides/skydive-cloud-vm.md). This page is the image.

## Build

From the repository root:

```sh
docker build -f docker/skydive-roborock/Dockerfile -t skydive-roborock:dev .
docker run --rm skydive-roborock:dev --version
docker image ls skydive-roborock:dev   # size
```

## Layout

Run it non-root (UID 10001) with `--read-only`; only `/data` is written.

| Path | Mode | What |
|---|---|---|
| `/run/secrets/portos/token` | read-only file | The Port OS access token, alone. |
| `/run/secrets/codex/auth.json` | read-only file | The ChatGPT sign-in: `access_token` and `account_id` only (`CODEX_HOME=/run/secrets/codex`). |
| `/config` | read-only directory | `robot.toml`. |
| `/data` | volume | Sessions and optional recordings (`--record`). Nothing is written without a flag that asks for it. |

## What works today

The binary reads its settings from `/config/robot.toml` (`--config`), the Port OS token from
`portos_token_file`, logs JSON lines with `log = "json"`, and exits with a code that says why it
stopped. `docker run --rm ... skydive-roborock:dev check --config /config/robot.toml` checks the
sign-ins, the robot's endpoint, chatgpt.com and STUN without moving the robot. The settings,
`check` and the exit codes are in
[`docs/guides/skydive-library.md`](../../docs/guides/skydive-library.md#checks-settings-and-exit-codes).
