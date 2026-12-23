# Skydive resource tests

Memory and CPU are acceptance criteria for every role in the [platform plan](../skydive-platform-plan.md).
The plan names R1–R6 without a list; the wording below is **proposed** and follows its text: R1–R3 are asked
for in P1, then a constrained robot run (P2), operator measurements (P3), native capture (P4) and paired
local and VM runs (P5).

| ID | Criterion | How measured | Status |
| --- | --- | --- | --- |
| R1 (proposed) | Peak memory per role stays inside a stated bound | Peak resident memory from the OS during a fixed-length run (`docker stats` for containers) | Container limits only so far; no per-role figures |
| R2 (proposed) | CPU per fresh frame | CPU time over a run divided by frames actually delivered, not by wall time | Not yet; the local Xfce sizing found half a CPU the lowest quota that met every screenshot deadline and sustained the short video target (see the plan) |
| R3 (proposed) | Copies of frame data are counted and none is added unmeasured | Instrumented copy counter at each consumer hand-off; shared immutable buffers | Not yet |
| R4 (proposed) | Media pools and scratch arenas are preallocated, bounded and session-owned | Memory stays flat over a long run; allocator counters | Not yet |
| R5 (proposed) | The smallest tested configuration keeps results, timing and safe interruption (robot role) | Docker run with CPU and memory limits, simulator script | Passing: the Linux ARM64 simulator finished 72 of 72 turns in Docker Desktop at one CPU and 256 MiB (plan, "Where the code stands"); 2 CPU, 1 GiB on the Azure VM ([results](../guides/skydive-cloud-vm.md#where-each-rung-stands)) |
| R6 (proposed) | Paired local and VM runs agree within a stated margin | Same script, same image, desktop and VM, compared timings | Partly: rung 4 reaction time compared against the desktop in the cloud guide; no paired memory or CPU run |

Record peak memory, CPU per fresh frame and the smallest tested configuration with each result. Report
numbers from a run, not an estimate. Keep native surfaces on the GPU where supported and measure each copy
that remains.
