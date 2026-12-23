use portos_skydive_audio::{PcmSource, WavEnd, WavSource};
use portos_skydive_session::latency::speech::{Audio, Speech};

pub fn clip() -> Vec<f32> {
    let mut pcm = vec![0.0; 48 * 100];
    pcm.extend((0..48 * 600).map(|n| if n % 120 < 60 { 0.12 } else { -0.12 }));
    pcm.resize(48 * 1100, 0.0);
    pcm
}

pub fn boundaries() -> (u64, u64, u64) {
    let mut pcm = Vec::new();
    WavSource::new(clip(), WavEnd::Stop, false).read(&mut pcm).unwrap();
    let mut speech = Speech::default();
    let mut times = (0, 0, 0);
    for (n, chunk) in pcm.chunks(317).enumerate() {
        speech.pcm(n as u64 * 317, 0, chunk, &[], |e| match e {
            Audio::Start { at, .. } => times.0 = at,
            Audio::End { at, index, detected } => {
                assert_eq!(index, 33600);
                times.1 = at;
                times.2 = detected;
            }
            _ => {}
        });
    }
    times
}
