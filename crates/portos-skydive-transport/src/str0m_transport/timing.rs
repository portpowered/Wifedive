use super::{Driver, Event};
use crate::timing::Timing;

const US_PER_SECOND: u64 = 1_000_000;
/// The Opus RTP clock is fixed at 48 kHz (RFC 7587 section 4.1).
const OPUS_RTP_HZ: u64 = 48_000;

impl Driver {
    pub(super) fn observe(&self, event: Timing) {
        self.timing.observe(event);
    }

    pub(super) fn observe_stats(&self, event: &Event) {
        match event {
            Event::PeerStats(stats) => {
                if let Some(us) = selected_ice_rtt(stats) {
                    self.observe(Timing::IceRtt(us));
                }
                if let Some(pair) = &stats.selected_candidate_pair
                    && self.remote.replace(Some(pair.remote.addr)) != Some(pair.remote.addr)
                {
                    tracing::debug!(remote = %pair.remote.addr, "skydive transport: media flows to this remote candidate");
                    self.observe(Timing::RemoteCandidate(pair.remote.addr));
                }
            }
            Event::MediaEgressStats(stats) if Some(stats.mid) == self.video_mid => {
                self.observe(Timing::VideoEgress {
                    nacks: stats.nacks,
                    plis: stats.plis,
                    firs: stats.firs,
                    packets_lost: stats.remote.as_ref().map(|r| r.packets_lost),
                    loss: stats.loss,
                });
            }
            Event::MediaEgressStats(stats) if Some(stats.mid) == self.audio_mid => {
                if let Some(remote) = &stats.remote {
                    self.observe(Timing::AudioSendJitter(u64::from(remote.jitter) * US_PER_SECOND / OPUS_RTP_HZ));
                }
            }
            Event::MediaIngressStats(stats) if Some(stats.mid) == self.audio_mid => {
                self.observe(Timing::AudioReceiveJitter(u64::from(stats.jitter) * US_PER_SECOND / OPUS_RTP_HZ));
            }
            _ => {}
        }
    }
}

fn selected_ice_rtt(stats: &str0m::stats::PeerStats) -> Option<u64> {
    let rtt = stats.selected_candidate_pair.as_ref()?.current_round_trip_time?;
    Some(u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use str0m::net::Protocol;
    use str0m::stats::{CandidatePairStats, CandidateStats, PeerStats};

    use super::*;
    use std::time::Instant;

    #[test]
    fn rtt_uses_only_the_nominated_ice_pairs_stun_sample() {
        let candidate = CandidateStats { addr: ([127, 0, 0, 1], 9).into() };
        let mut stats = PeerStats {
            peer_bytes_rx: 0,
            peer_bytes_tx: 0,
            bytes_rx: 0,
            bytes_tx: 0,
            timestamp: Instant::now(),
            bwe_tx: None,
            egress_loss_fraction: None,
            ingress_loss_fraction: None,
            rtt: Some(Duration::from_millis(99)),
            selected_candidate_pair: None,
        };
        assert_eq!(selected_ice_rtt(&stats), None);
        stats.selected_candidate_pair = Some(CandidatePairStats {
            protocol: Protocol::Udp,
            local: candidate.clone(),
            remote: candidate,
            current_round_trip_time: None,
            total_round_trip_time: Duration::ZERO,
            responses_received: 0,
        });
        assert_eq!(selected_ice_rtt(&stats), None);
        if let Some(pair) = &mut stats.selected_candidate_pair {
            pair.current_round_trip_time = Some(Duration::from_micros(4_321));
        }
        assert_eq!(selected_ice_rtt(&stats), Some(4_321));
    }
}
