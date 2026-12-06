//! TCP side: small SO_SNDBUF so backlog builds in our own queue (where it is measurable),
//! one writer thread draining that queue, and a reader thread parsing control frames.

use crate::Event;
use pixacast_proto::proto::{Event as PEvent, FrameParser};

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::unix::io::AsRawFd;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

pub fn set_sndbuf(s: &TcpStream, bytes: i32) -> bool {
    let val: libc::c_int = bytes as libc::c_int;
    unsafe {
        libc::setsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &val as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) == 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Video,
    Audio,
    Ctl,
}

struct Item {
    data: Vec<u8>,
    t: Instant,
}

#[derive(Default)]
struct Inner {
    q: VecDeque<Item>,
    bytes: usize,
    closing: bool,
    dead: Option<String>,
    sent_bytes: u64,
    max_age_ms: u64,
}

pub struct SendQueue {
    m: Mutex<Inner>,
    cv: Condvar,
}

impl SendQueue {
    pub fn new() -> Arc<SendQueue> {
        Arc::new(SendQueue { m: Mutex::new(Inner::default()), cv: Condvar::new() })
    }

    pub fn push(&self, kind: Kind, data: Vec<u8>) {
        let _ = kind;
        let mut g = self.m.lock().unwrap();
        if g.closing || g.dead.is_some() {
            return;
        }
        g.bytes += data.len();
        g.q.push_back(Item { data, t: Instant::now() });
        self.cv.notify_one();
    }

    /// (queued bytes, age of the oldest queued item in ms)
    pub fn backlog(&self) -> (usize, u64) {
        let g = self.m.lock().unwrap();
        let age = g.q.front().map(|i| i.t.elapsed().as_millis() as u64).unwrap_or(0);
        (g.bytes, age)
    }

    pub fn take_max_age(&self) -> u64 {
        let mut g = self.m.lock().unwrap();
        let age = g.q.front().map(|i| i.t.elapsed().as_millis() as u64).unwrap_or(0);
        let m = g.max_age_ms.max(age);
        g.max_age_ms = 0;
        m
    }

    pub fn dead(&self) -> Option<String> {
        self.m.lock().unwrap().dead.clone()
    }

    pub fn close(&self) {
        let mut g = self.m.lock().unwrap();
        g.closing = true;
        self.cv.notify_all();
    }

    pub fn spawn_writer(self: &Arc<Self>, mut s: TcpStream) -> JoinHandle<()> {
        let me = self.clone();
        let pace_kbps: u64 = std::env::var("PXC_TEST_LINK_KBPS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        thread::Builder::new()
            .name("net-tx".into())
            .spawn(move || loop {
                let item = {
                    let mut g = me.m.lock().unwrap();
                    loop {
                        if let Some(it) = g.q.pop_front() {
                            g.bytes -= it.data.len();
                            let age = it.t.elapsed().as_millis() as u64;
                            g.max_age_ms = g.max_age_ms.max(age);
                            break it;
                        }
                        if g.closing {
                            return;
                        }
                        g = me.cv.wait(g).unwrap();
                    }
                };
                if let Err(e) = s.write_all(&item.data) {
                    let mut g = me.m.lock().unwrap();
                    g.dead = Some(format!("send failed: {}", e));
                    g.q.clear();
                    g.bytes = 0;
                    return;
                }
                me.m.lock().unwrap().sent_bytes += item.data.len() as u64;
                if pace_kbps > 0 {
                    thread::sleep(std::time::Duration::from_micros(item.data.len() as u64 * 8 * 1000 / pace_kbps));
                }
            })
            .expect("spawn writer")
    }
}

pub fn spawn_reader(mut s: TcpStream, tx: Sender<Event>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("net-rx".into())
        .spawn(move || {
            let mut p = FrameParser::new(true);
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match s.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(Event::Closed("EOF".into()));
                        return;
                    }
                    Ok(n) => {
                        p.push(&buf[..n]);
                        loop {
                            match p.next() {
                                Ok(Some(PEvent::Frame(f))) => {
                                    if tx.send(Event::Ctl(f)).is_err() {
                                        return;
                                    }
                                }
                                Ok(Some(PEvent::Preamble { major, minor })) => {
                                    if tx.send(Event::Preamble(major, minor)).is_err() {
                                        return;
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    let _ = tx.send(Event::Closed(format!("framing error: {}", e)));
                                    return;
                                }
                            }
                        }
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                    Err(e) => {
                        let _ = tx.send(Event::Closed(format!("read error: {}", e)));
                        return;
                    }
                }
            }
        })
        .expect("spawn reader")
}
