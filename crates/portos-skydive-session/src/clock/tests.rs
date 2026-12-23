use super::*;

/// A small deterministic generator, so the test needs no dependency.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }
}

fn clock() -> SessionClock {
    SessionClock::from(media::ClockMap::from_reading(media::MonoTime(7_654_321_987), 17_000_000_000_123_456))
}

#[test]
fn core_and_media_agree_on_every_instant() {
    let c = clock();
    let mut rng = Lcg(42);
    for _ in 0..1_000_000 {
        // Up to about a day after the origin, in whole nanoseconds.
        let mono = c.media.mono0.0 + rng.next() % 86_400_000_000_000;
        let ntp = c.core.ntp_at(core::MonoTime(mono));
        assert_eq!(ntp.0, c.media.ntp_ms(media::MonoTime(mono)).0, "mono {mono}");
        let back = c.core.mono_at(ntp);
        assert_eq!(back.0, c.media.mono(media::NtpMs(ntp.0)).0, "ntp {}", ntp.0);
    }
}

#[test]
fn the_origin_is_shared() {
    let c = clock();
    assert_eq!((c.core.mono0.0, c.core.ntp0.0), (c.media.mono0.0, c.media.ntp0.0));
}

#[test]
fn sample_pairs_a_monotonic_origin_with_wall_time() {
    let c = SessionClock::sample();
    // After 2020 and before 2100, in NTP milliseconds.
    assert!(c.media.ntp0.0 > media::NTP_UNIX_OFFSET_MS + 1_577_836_800_000);
    assert!(c.media.ntp0.0 < media::NTP_UNIX_OFFSET_MS + 4_102_444_800_000);
    assert_eq!(c.core.ntp0.0, c.media.ntp0.0);
}
