# Skydive on macOS: reference

What a native macOS Wifedive needs, from section 4 of the [platform plan](../skydive-platform-plan.md#4-bring-full-wifedive-to-macos).
Nothing here is implemented yet; the headless robot already runs on the Mac and the viewer is the next
check.

| Need | Approach |
| --- | --- |
| Screen capture | ScreenCaptureKit, in the signed-in user's session, with a stable app identity and an explicit display. Start with the portable encoder, then measure VideoToolbox. |
| Grants | Screen Recording for capture and Accessibility for input. `wifedive check` must tell unsupported, permission denied, no interactive session and ready apart. |
| Input | CGEvent only after the grant check ([`grant.rs`](../../crates/portos-skydive-session/src/edge/grant.rs)) and the physical-interruption check pass. Policy stays in the plugin engine ([contract](../computer-use-contract.md)). |
| Owner microphone | Core Audio capture, behind the optional device package. Muted startup, immediate mute on focus loss, and `off` must never open a device. |
| Viewer | On the main thread ([`view.rs`](../../crates/skydive-roborock/src/view.rs)); it mirrors the panel and takes no driving input. Needs no screen or input permission. |
| Distribution | Signing, permission descriptions and helper identity via [`scripts/package.py`](../../scripts/package.py). Signing is deferred. |

**CI.** The macOS nextest job excludes five Wifedive crates: `portos-skydive`, `portos-skydive-session`,
`portos-skydive-media`, `portos-skydive-input` and `portos-skydive-overlay` (see
[`ci.yml`](../../.github/workflows/ci.yml)).
Remove each exclusion as its part passes on macOS.

**Claims.** Apple silicon only. Intel Mac support is unclaimed until verified on matching hardware.
Test with a disposable app; report capture and control separately.
