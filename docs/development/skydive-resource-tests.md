# Skydive resource tests

Memory and CPU are acceptance criteria for every role in the [platform plan](../skydive-platform-plan.md).
The plan names R1–R6 without a list; the wording below is **proposed** and follows its text: R1–R3 are asked
for in P1, then a constrained robot run (P2), operator measurements (P3), native capture (P4) and paired
local and VM runs (P5).

| ID | Criterion | How measured | Status |
| --- | --- | --- | --- |
| R1 (proposed) | Peak memory per role stays inside a stated bound | Peak resident memory from the OS during a fixed-length run (`docker stats` for containers) | Measured, 60 s simulator runs ([below](#measured-2026-12-23)): robot container 38 MiB through `join` (26 MiB without), desktop `join` 27 MiB. No bound stated yet |
| R2 (proposed) | CPU per fresh frame | CPU time over a run divided by frames actually delivered, not by wall time | Measured ([below](#measured-2026-12-23)): robot container 11.3 ms per picture delivered through the relay, desktop `join` 1.2 ms per picture shown. Earlier, the local Xfce sizing found half a CPU the lowest quota that met every screenshot deadline and sustained the short video target (see the plan) |
| R3 (proposed) | Copies of frame data are counted and none is added unmeasured | Instrumented copy counter at each consumer hand-off; shared immutable buffers | Not yet |
| R4 (proposed) | Media pools and scratch arenas are preallocated, bounded and session-owned | Memory stays flat over a long run; allocator counters | Not yet |
| R5 (proposed) | The smallest tested configuration keeps results, timing and safe interruption (robot role) | Docker run with CPU and memory limits, simulator script | Passing: the Linux ARM64 simulator finished 72 of 72 turns in Docker Desktop at one CPU and 256 MiB (plan, "Where the code stands"); 2 CPU, 1 GiB on the Azure VM ([results](../guides/skydive-cloud-vm.md#where-each-rung-stands)) |
| R6 (proposed) | Paired local and VM runs agree within a stated margin | Same script, same image, desktop and VM, compared timings | Measured ([below](#measured-2026-12-23)): the same 60 s script used 8.2 CPU s natively on the desktop and 9.1 CPU s in the VM's container (11% apart); rung 4 reaction time compared in the cloud guide. No margin stated yet |

Record peak memory, CPU per fresh frame and the smallest tested configuration with each result. Report
numbers from a run, not an estimate. Keep native surfaces on the GPU where supported and measure each copy
that remains.

## Measured 2026-12-23

`scripts/skydive-vm.py trial resources local vm-plain --seconds 60`. Every run was the same 60 s
simulator script (`--robot sim --no-agent`, a loop of moves and turns; no model). VM: the
`Standard_D2as_v5` (2 vCPUs), image `bb0afe24`, `--cpus 2 --memory 1g`, a fresh container for each
run, nothing compiling on the VM. Desktop: the owner's Windows 11 machine, release build.

| Role | Run | Peak memory | CPU | Per frame |
| --- | --- | --- | --- | --- |
| Robot (container) | through `join` and the relay: panel encoded and sent | 38 MiB (cgroup `memory.peak`; `docker stats` max 38 MiB, 31 samples) | 20.5 s, 34% of one core | 11.3 ms per picture delivered (1,809) |
| Operator (desktop `join`, `--no-view --mic off`) | the same call | 27 MiB (peak working set) | 2.1 s | 1.2 ms per picture shown (1,809) |
| Robot (container) | no `join`: panel drawn, nothing encoded | 26 MiB (`memory.peak`) | 9.1 s, 15% of one core | about 5 ms per panel, taking the 30 panels a second the other runs drew |
| Robot (desktop, native) | no `join` | 42 MiB (peak working set) | 8.2 s, 14% of one core | 4.5 ms per panel (1,815) |

- R6: the two runs without `join` agree within 11% on CPU. Memory is measured differently on each
  OS (cgroup charge against a Windows working set, which counts shared DLL pages), so it does not
  compare directly.
- Encoding and sending the panel through the relay more than doubles the robot's CPU: 11.3 ms
  against about 5 ms per frame.
- A first `resources` run, while another job compiled on the VM, measured 31.4 CPU s (17.3 ms per
  picture) and 43 MiB for the same call: run it on a quiet VM. The trial refuses to start while
  `rustc` runs.
- The image predates the summary's panel count, so the container's own panel count is missing; the
  pictures `join` received stand in for frames delivered.
