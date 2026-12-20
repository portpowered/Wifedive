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

## What works today, and what is next

The binary in this image still reads the Port OS link from a home directory and takes its
settings as flags. These come with `check` and the config file, and the guide uses them already
where it says so: `--config`, `--portos-token-file`, `--log json`, `check`, and the sign-in exit
codes. Until then, `--version` and `--help` are what the image can be checked with.
