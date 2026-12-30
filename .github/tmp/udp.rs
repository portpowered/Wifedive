// Temporary: does a UDP socket on loopback lose datagrams when receives time out?
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn run(mode: &str, secs: u64) {
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = rx.local_addr().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let sender = std::thread::spawn(move || {
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (end, mut n, mut r) = (Instant::now() + Duration::from_secs(secs), 0u32, 1u64);
        while Instant::now() < end {
            r ^= r << 13; r ^= r >> 7; r ^= r << 17;
            tx.send_to(&n.to_le_bytes(), to).unwrap();
            n += 1;
            std::thread::sleep(Duration::from_micros(r % 7000));
        }
        std::thread::sleep(Duration::from_millis(500));
        flag.store(true, Relaxed);
        for _ in 0..5 { let _ = tx.send_to(&u32::MAX.to_le_bytes(), to); }
        n
    });
    match mode {
        "timeout" => rx.set_read_timeout(Some(Duration::from_millis(5))).unwrap(),
        "nonblocking" => rx.set_nonblocking(true).unwrap(),
        _ => {}
    }
    let (mut got, mut timeouts, mut buf) = (0u32, 0u32, [0u8; 2000]);
    loop {
        match rx.recv_from(&mut buf) {
            Ok((4, _)) if buf[..4] == u32::MAX.to_le_bytes() => break,
            Ok(_) => got += 1,
            Err(_) => { timeouts += 1; if mode == "nonblocking" { std::thread::sleep(Duration::from_millis(1)); } }
        }
        if done.load(Relaxed) && mode != "blocking" { break; }
    }
    let sent = sender.join().unwrap();
    println!("{mode}: sent {sent} lost {} timeouts {timeouts}", sent - got);
}

fn main() {
    let load: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    for _ in 0..load { std::thread::spawn(|| loop { std::hint::spin_loop() }); }
    println!("load {load}");
    let runs: Vec<_> = ["timeout", "timeout", "blocking", "nonblocking"].map(|m| std::thread::spawn(move || run(m, 40))).into();
    for r in runs { r.join().unwrap(); }
}
