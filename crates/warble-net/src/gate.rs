// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What stands in front of the relay of a member who gives others only a part of their upload.

use std::io;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::{AbortHandle, JoinSet};

/// How much may go out at once after a pause.
const BURST: Duration = Duration::from_millis(100);
/// How much is read at a time.
const PIECE: usize = 8 << 10;
/// Whoever takes nothing for this long is gone.
const STUCK: Duration = Duration::from_secs(10);
/// The relay says something to each of its guests several times a minute, so this is only silent for others.
const QUIET: Duration = Duration::from_secs(60);
/// How many there may be at a time. Each takes three open files, and macOS often allows a program only 256.
const MOST: usize = if cfg!(target_os = "macos") { 64 } else { 256 };

/// What all connections together may send.
struct Share {
    /// In kbps.
    most: AtomicU32,
    /// How many bytes may go out right now, and when that was. It is less than nothing after a piece that was too long.
    left: Mutex<(f64, Instant)>,
    sent: AtomicU64,
}

impl Share {
    /// Waits until these bytes may go out.
    async fn take(&self, n: usize) {
        loop {
            let wait = {
                let mut left = self.left.lock().expect("nobody panics here");
                let (rate, now) = (f64::from(self.most.load(Ordering::Relaxed)) * 125.0, Instant::now());
                let new = now.duration_since(left.1).as_secs_f64() * rate;
                *left = ((left.0 + new).min(rate * BURST.as_secs_f64()), now);
                if left.0 >= 0.0 {
                    left.0 -= n as f64;
                    self.sent.fetch_add(n as u64, Ordering::Relaxed);
                    return;
                }
                -left.0 / rate
            };
            // The limit may change meanwhile.
            tokio::time::sleep(Duration::from_secs_f64(wait.clamp(0.001, 0.2))).await;
        }
    }
}

/// Takes the connections for a relay that only this PC can reach, and lets no more out than it may.
pub struct Gate {
    share: Arc<Share>,
    task: AbortHandle,
}

impl Gate {
    pub fn open(outside: TcpListener, relay: SocketAddr, most: u32) -> io::Result<Self> {
        outside.set_nonblocking(true)?;
        let outside = tokio::net::TcpListener::from_std(outside)?;
        let share = Share {
            most: AtomicU32::new(most.max(1)),
            left: Mutex::new((0.0, Instant::now())),
            sent: AtomicU64::new(0),
        };
        let share = Arc::new(share);
        let s = share.clone();
        let task = tokio::spawn(async move {
            // They all end with this.
            let mut all = JoinSet::new();
            loop {
                while all.try_join_next().is_some() {}
                if all.len() >= MOST {
                    all.join_next().await;
                }
                match outside.accept().await {
                    Ok((c, _)) => _ = all.spawn(pass(c, relay, s.clone())),
                    // There may be too many open files for a moment.
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
        Ok(Self { share, task: task.abort_handle() })
    }

    pub fn set_most(&self, kbps: u32) {
        self.share.most.store(kbps.max(1), Ordering::Relaxed);
    }

    /// How many bytes went out to others so far.
    pub fn sent(&self) -> u64 {
        self.share.sent.load(Ordering::Relaxed)
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn pass(outside: TcpStream, relay: SocketAddr, share: Arc<Share>) -> io::Result<()> {
    let inside = TcpStream::connect(relay).await?;
    outside.set_nodelay(true)?;
    inside.set_nodelay(true)?;
    let ((mut from, mut to), (mut back, mut there)) = (outside.into_split(), inside.into_split());
    let comes = async {
        tokio::io::copy(&mut from, &mut there).await?;
        there.shutdown().await
    };
    let goes = async {
        let mut b = vec![0; PIECE];
        loop {
            let n = tokio::time::timeout(QUIET, back.read(&mut b)).await??;
            if n == 0 {
                return to.shutdown().await;
            }
            share.take(n).await;
            tokio::time::timeout(STUCK, to.write_all(&b[..n])).await??;
        }
    };
    // Whatever the relay ends is over, also if the other side says nothing about it.
    tokio::select! {
        r = goes => r,
        Err(e) = comes => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two take as much as they can get, and together they get no more than there is for them.
    #[tokio::test(flavor = "multi_thread")]
    async fn all_of_them_share_it() {
        let any = SocketAddr::from(([127, 0, 0, 1], 0));
        let relay = tokio::net::TcpListener::bind(any).await.unwrap();
        let at = relay.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut c, _) = relay.accept().await.unwrap();
                tokio::spawn(async move {
                    // It sends back what it hears first, and then more than anyone can take.
                    let mut b = [0; 5];
                    c.read_exact(&mut b).await.unwrap();
                    c.write_all(&b).await.unwrap();
                    while c.write_all(&[7; 4096]).await.is_ok() {}
                });
            }
        });
        let outside = TcpListener::bind(any).unwrap();
        let door = outside.local_addr().unwrap();
        let gate = Gate::open(outside, at, 4000).unwrap();
        let mut all = vec![];
        for _ in 0..2 {
            let mut c = TcpStream::connect(door).await.unwrap();
            c.write_all(b"hello").await.unwrap();
            let mut b = [0; 5];
            c.read_exact(&mut b).await.unwrap();
            assert_eq!(&b, b"hello");
            all.push(tokio::spawn(async move { while c.read(&mut [0; 4096]).await.is_ok_and(|n| n > 0) {} }));
        }
        for most in [4000, 40_000, 1000] {
            gate.set_most(most);
            // What was too much before is made up for first.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (start, before) = (Instant::now(), gate.sent());
            tokio::time::sleep(Duration::from_secs(1)).await;
            let kbps = (gate.sent() - before) as f64 / 125.0 / start.elapsed().as_secs_f64();
            let part = kbps / f64::from(most);
            assert!((0.5..1.2).contains(&part), "{kbps} instead of {most} kbps");
        }
        // Without it nobody gets anything any more.
        drop(gate);
        for c in all {
            tokio::time::timeout(Duration::from_secs(5), c).await.unwrap().unwrap();
        }
        assert!(TcpStream::connect(door).await.is_err());
    }
}
