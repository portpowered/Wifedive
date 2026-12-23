# Skydive Azure tests

Trials from section 6 of the [platform plan](../skydive-platform-plan.md#6-decide-when-to-use-azure). All
run in West US 2. **Every VM create, resize or delete, and every live robot rung, needs the owner's
go-ahead each time.** Results so far are in the cloud VM guide
([where each rung stands](../guides/skydive-cloud-vm.md#where-each-rung-stands)); this page does not repeat
them.

## Headless robot (AZ)

| Trial | What it shows | Status |
| --- | --- | --- |
| AZ-1 | Minimal image on the VM: `--version`, simulator smoke, `check` with injected tokens, JSON logs, exit codes, size and resources | Passed for rungs 1–3 on a `Standard_D2as_v5`; the distroless image is 66 MB, under the 150 MB target (see the guide) |
| AZ-2 | `join` from the desktop through a real TURN relay: owner audio, panel video, every way to stop | Rung 4 ran through `join` and the relay on the VM (see the guide); a Mac operator and the stop cases are not yet run |
| AZ-3 | Token injection and rotation, renewal with the operator offline, clean stop at expiry, volume ownership, service restarts | Not yet |
| AZ-4 | The live robot: validation ladder rungs 5–7 with redacted evidence | Rung 5 passed with `--stationary` (camera only, see the guide); rungs 6–7 move the robot and need the owner's go-ahead each time |

## Linux desktop (D)

| Trial | What it shows | Status |
| --- | --- | --- |
| D1 | Generic `computer-use` sessions and observations on a graphical VM | Not yet; no Linux backend |
| D2 | Wifedive capture, RTC and guarded input | Not yet; needs D1's backend and the [Linux session work](skydive-linux-sessions.md) |

Use separate prebuilt native artifacts, a real user login and the display stack under test. Keep x86-64,
ARM64, Xorg and Wayland results separate. Try a local ARM VM first.

## Cost

| Item | Note |
| --- | --- |
| `Standard_D2as_v5` | About USD 60–70 a month while running. Check West US 2 on-demand prices before each trial and report cost per valid pass. |
| Stopped VM | Deallocating stops compute charges; disks and public addresses still bill. |
| Other sizes | A 1-vCPU size finds the lower bound; a larger one serves the first Wayland comparison. |

Delete trial VMs and their disks when the trial ends, with the owner's go-ahead.
