use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};
fn errno() -> i32 { std::io::Error::last_os_error().raw_os_error().unwrap_or(0) }
fn so_error(fd: i32) -> i32 {
    let (mut e, mut l) = (0i32, 4u32);
    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut e).cast(), &raw mut l) };
    e
}
fn poll(fd: i32) -> String {
    let mut p = libc::pollfd { fd, events: libc::POLLIN | libc::POLLOUT, revents: 0 };
    let r = unsafe { libc::poll(&mut p, 1, 200) };
    format!("poll={r}/{:#x}", p.revents)
}
fn peer(fd: i32) -> i32 {
    let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let mut l = size_of::<libc::sockaddr_un>() as u32;
    if unsafe { libc::getpeername(fd, (&raw mut a).cast(), &raw mut l) } == 0 { 0 } else { errno() }
}
fn probe(fd: i32) -> String {
    let p = poll(fd);
    let n = peer(fd);
    let k = kq(fd);
    let mut b = [0u8; 1];
    let r = unsafe { libc::read(fd, b.as_mut_ptr().cast(), 1) };
    let re = if r < 0 { errno() } else { 0 };
    let e = so_error(fd);
    let w = unsafe { libc::send(fd, b.as_ptr().cast(), 1, 0) };
    let we = if w < 0 { errno() } else { 0 };
    format!("{p} getpeername={n} fresh_kq={k} read={r}/{re} so_error={e} send={w}/{we}")
}
/// Registers as mio does, and says what arrives in 500 ms.
#[cfg(target_os = "macos")]
fn kq(fd: i32) -> String {
    unsafe {
        let q = libc::kqueue();
        let f = libc::EV_CLEAR | libc::EV_RECEIPT | libc::EV_ADD;
        let mk = |filter| libc::kevent { ident: fd as usize, filter, flags: f, fflags: 0, data: 0, udata: std::ptr::null_mut() };
        let mut c = [mk(libc::EVFILT_READ), mk(libc::EVFILT_WRITE)];
        let rc = libc::kevent(q, c.as_ptr(), 2, c.as_mut_ptr(), 2, std::ptr::null());
        let receipts = [c[0].data, c[1].data];
        let t = libc::timespec { tv_sec: 0, tv_nsec: 500_000_000 };
        let mut out: [libc::kevent; 4] = std::mem::zeroed();
        let n = libc::kevent(q, std::ptr::null(), 0, out.as_mut_ptr(), 4, &t);
        libc::close(q);
        let ev: Vec<_> = out[..n.max(0) as usize].iter().map(|e| format!("{}:{:#x}:{}", e.filter, e.flags, e.fflags)).collect();
        format!("reg{rc}{receipts:?} n={n} {ev:?}")
    }
}
#[cfg(not(target_os = "macos"))]
fn kq(_: i32) -> String { "-".into() }
fn dir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dg{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
fn raw(tally: &mut BTreeMap<String, u32>, until: Instant) {
    let d = dir();
    let mut i = 0u32;
    while Instant::now() < until {
        i += 1;
        let path = d.join(format!("r{i}"));
        let l = UnixListener::bind(&path).unwrap();
        let t = std::thread::spawn(move || drop(l));
        loop {
            unsafe {
                let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
                libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
                let mut a: libc::sockaddr_un = std::mem::zeroed();
                a.sun_family = libc::AF_UNIX as _;
                for (x, y) in a.sun_path.iter_mut().zip(path.to_str().unwrap().bytes()) { *x = y as _; }
                let r = libc::connect(fd, (&raw const a).cast(), size_of::<libc::sockaddr_un>() as u32);
                let e = if r < 0 { errno() } else { 0 };
                let key;
                let refused = e != 0 && e != libc::EINPROGRESS;
                if refused { key = format!("connect errno {e}"); }
                else {
                    let k = kq(fd);
                    if k.contains("n=0") { let p = probe(fd); println!("RAW SILENT i={i} connect={e} {k} | {p} | closer finished={}", t.is_finished()); key = format!("connect {e} SILENT {k}"); }
                    else { key = format!("connect {e} {k} so_error={}", so_error(fd)); }
                }
                libc::close(fd);
                *tally.entry(key).or_default() += 1;
                if refused { break; }
            }
        }
        t.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }
    println!("raw iterations {i}");
}
async fn tok(until: Instant, tally: &mut BTreeMap<String, u32>) {
    let d = dir();
    let mut i = 0u32;
    while Instant::now() < until {
        i += 1;
        let path = d.join(format!("t{i}"));
        let l = UnixListener::bind(&path).unwrap();
        let t = std::thread::spawn(move || drop(l));
        loop {
            let mut c = Box::pin(tokio::net::UnixStream::connect(&path));
            match tokio::time::timeout(Duration::from_secs(1), &mut c).await {
                Ok(Ok(_)) => *tally.entry("tokio ok".into()).or_default() += 1,
                Ok(Err(e)) => { *tally.entry(format!("tokio {:?}/{:?}", e.kind(), e.raw_os_error())).or_default() += 1; if e.raw_os_error() != Some(libc::ECONNRESET) { break } }
                Err(_) => {
                    *tally.entry("tokio HUNG".into()).or_default() += 1;
                    let mut fds = String::new();
                    for fd in 3..64 {
                        let (mut ty, mut len) = (0i32, 4u32);
                        if unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE, (&raw mut ty).cast(), &raw mut len) } == 0 { fds += &format!(" [fd {fd}: {}]", probe(fd)); }
                    }
                    println!("TOKIO HUNG i={i} closer finished={}{fds}", t.is_finished());
                    break;
                }
            }
        }
        t.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }
    println!("tokio iterations {i}");
}
fn main() {
    let mut tally = BTreeMap::new();
    raw(&mut tally, Instant::now() + Duration::from_secs(20));
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(tok(Instant::now() + Duration::from_secs(20), &mut tally));
    for (k, v) in tally { println!("{v:>8} {k}"); }
}
