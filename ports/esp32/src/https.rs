//! The HTTPS front on the chip (feature `https`): connections on port 443,
//! each with its own BearSSL engine (tls.rs) between the socket and the
//! core, and the router asked to forward the port (ucore::portmap).
//!
//! The core sees an HTTPS connection as any other: `recv` gives it the
//! decrypted request, `send` encrypts its response. It never knows.
//!
//! Randomness: every connection's engine is seeded from the chip's random
//! number generator, which is truly random while the radio is on (always,
//! on a board on Wi-Fi). Signatures do not depend on it: BearSSL's ECDSA is
//! deterministic (RFC 6979).

use alloc::vec::Vec;
use core::net::Ipv4Addr;
use esp_println::println;
use smoltcp::iface::SocketHandle;
use smoltcp::phy::Device;
use smoltcp::socket::{tcp, udp};
use smoltcp::wire::{IpAddress, IpEndpoint};
use ucore::bundle::{Env, TLS_CERT, TLS_KEY};
use ucore::platform::{NetError, NetKind};
use ucore::portmap::{Mapper, SERVER_PORT};

use crate::net::{now_ms, Chip, Kind};
use crate::tls::{Front, Identity, CLOSED, RECVREC, SENDREC};

pub const HTTPS_PORT: u16 = 443;
/// HTTPS connections at once, with those still closing: each holds about
/// 13 KB of engine and record buffer (tls/front.c says why not more).
const MAX_TLS: usize = 2;
/// The longest a closed connection is given to send what it still holds.
const CLOSE_MS: u64 = 5_000;
const RX: usize = 1024;
const TX: usize = 2048;
/// Heap kept free for the core when an HTTPS client comes: its worst case
/// (DESIGN.md) runs close to the whole heap of a board without PSRAM.
const RESERVE: usize = 24 * 1024;

pub struct Https {
    id: Identity,
    listening: Option<SocketHandle>,
    /// Connections the core holds.
    open: usize,
    /// Closed by the core, still sending their last records and the
    /// close_notify.
    closing: Vec<(SocketHandle, Front, u64)>,
    map: Option<(Mapper, Option<SocketHandle>)>,
    /// When a client was last turned away for want of memory (said once a
    /// minute at most).
    refused: Option<u64>,
}

/// The front, if `env.json` names the board's internet address and the
/// bundle has the certificate and key for it.
pub fn load(bundle: &mut crate::store::Log, env: &Env, rng: &esp_hal::rng::Rng) -> Option<Https> {
    if env.public_host.is_empty() {
        return None;
    }
    let mut read = |name| bundle.read(name).ok().flatten();
    let (Some(cert), Some(key)) = (read(TLS_CERT), read(TLS_KEY)) else {
        println!("https: {} is set, but the bundle has no {TLS_CERT} and {TLS_KEY}: no HTTPS", env.public_host);
        return None;
    };
    if key.len() != 32 {
        println!("https: {TLS_KEY} is not a P-256 private key: no HTTPS");
        return None;
    }
    // Clients send no name for an address: then any is served.
    let mut host = if env.public_host.parse::<Ipv4Addr>().is_ok() { Vec::new() } else { env.public_host.to_ascii_lowercase().into_bytes() };
    host.push(0);
    let mut nonce = [0u8; 12];
    rng.read(&mut nonce);
    let map = env.map_port.then(|| (Mapper::new(HTTPS_PORT, nonce), None));
    println!("https: on port {HTTPS_PORT} for {}{}", env.public_host, if map.is_some() { "" } else { " (port mapping off)" });
    Some(Https { id: Identity { cert: cert.leak(), key: key.leak(), host: host.leak() }, listening: None, open: 0, closing: Vec::new(), map, refused: None })
}

/// Move what can move between the socket and the engine, both ways.
fn pump(f: &mut Front, s: &mut tcp::Socket) {
    loop {
        let mut moved = 0;
        if f.state() & SENDREC != 0 && s.can_send() {
            moved += s.send(|b| {
                let n = f.drain(b);
                (n, n)
            })
            .unwrap_or(0);
        }
        if f.state() & RECVREC != 0 && s.can_recv() {
            moved += s.recv(|b| {
                let n = f.feed(b);
                (n, n)
            })
            .unwrap_or(0);
        }
        if moved == 0 {
            return;
        }
    }
}

pub(crate) fn recv(f: &mut Front, s: &mut tcp::Socket, buf: &mut [u8]) -> Result<usize, NetError> {
    pump(f, s);
    let n = f.read(buf);
    if n > 0 {
        Ok(n)
    } else if f.state() & CLOSED != 0 || (!s.may_recv() && !s.can_recv()) {
        Ok(0)
    } else {
        Err(NetError::new(NetKind::WouldBlock, "nothing yet"))
    }
}

pub(crate) fn send(f: &mut Front, s: &mut tcp::Socket, data: &[u8]) -> Result<usize, NetError> {
    pump(f, s);
    if f.state() & CLOSED != 0 || !s.may_send() {
        return Err(NetError::new(NetKind::Reset, "connection reset"));
    }
    let n = f.write(data);
    pump(f, s);
    if n == 0 && !data.is_empty() {
        Err(NetError::new(NetKind::WouldBlock, "send buffer full"))
    } else {
        Ok(n)
    }
}

impl<D: Device> Chip<D> {
    /// A client on 443, with its engine, if there is room for one.
    pub(crate) fn https_accept(&mut self) -> Option<(SocketHandle, Front)> {
        let h = self.https.as_mut()?;
        let l = h.listening?;
        let state = self.sockets.get::<tcp::Socket>(l).state();
        if !matches!(state, tcp::State::Established | tcp::State::CloseWait) || h.open + h.closing.len() >= MAX_TLS {
            return None;
        }
        h.listening = None;
        // An HTTPS client never takes the core's last memory: without room
        // to spare it is turned away, and the app tries again.
        let mut seed = [0u8; 32];
        self.rng.read(&mut seed);
        let front = if esp_alloc::HEAP.free() >= Front::size() + RESERVE { Front::new(h.id, &seed) } else { None };
        let Some(front) = front else {
            self.sockets.get_mut::<tcp::Socket>(l).abort();
            self.closing.push(l);
            let now = now_ms();
            if h.refused.is_none_or(|t| now - t >= 60_000) {
                h.refused = Some(now);
                println!("https: turned a client away, {} KB of memory free", esp_alloc::HEAP.free() / 1024);
            }
            return None;
        };
        h.open += 1;
        Some((l, front))
    }

    /// The core closed an HTTPS connection: say close_notify, and let it
    /// finish sending in [`Self::https_poll`].
    pub(crate) fn https_close(&mut self, handle: SocketHandle, mut f: Front) {
        f.close();
        if let Some(h) = self.https.as_mut() {
            h.open -= 1;
            h.closing.push((handle, f, now_ms()));
        }
    }

    /// The listener, the handshakes, the closes and the router.
    pub(crate) fn https_poll(&mut self) {
        let Some(h) = self.https.as_mut() else { return };
        if h.listening.is_none() && h.open + h.closing.len() < MAX_TLS {
            let mut s = tcp::Socket::new(tcp::SocketBuffer::new(alloc::vec![0; RX]), tcp::SocketBuffer::new(alloc::vec![0; TX]));
            if s.listen(HTTPS_PORT).is_ok() {
                h.listening = Some(self.sockets.add(s));
            }
        }
        // Handshakes go on whether or not the core is reading.
        for o in self.open.iter_mut() {
            if let Kind::Tls(f) = &mut o.kind {
                pump(f, self.sockets.get_mut::<tcp::Socket>(o.handle));
            }
        }
        let now = now_ms();
        let mut i = 0;
        while i < h.closing.len() {
            let (handle, f, since) = &mut h.closing[i];
            let s = self.sockets.get_mut::<tcp::Socket>(*handle);
            pump(f, s);
            if f.state() & (SENDREC | CLOSED) == SENDREC && s.may_send() && now - *since < CLOSE_MS {
                i += 1;
            } else {
                s.close();
                self.closing.push(*handle);
                h.closing.swap_remove(i);
            }
        }
        self.portmap(now);
    }

    fn portmap(&mut self, now: u64) {
        let net = self.ip.zip(self.gateway).map(|(c, g)| (c.address(), g));
        let Some((mapper, sock)) = self.https.as_mut().and_then(|h| h.map.as_mut()) else { return };
        mapper.network(net, now);
        let Some(gw) = mapper.gateway() else {
            if let Some(s) = sock.take() {
                self.sockets.remove(s);
            }
            return;
        };
        let s = match *sock {
            Some(s) => s,
            None => {
                let meta = || alloc::vec![udp::PacketMetadata::EMPTY; 2];
                let mut u = udp::Socket::new(udp::PacketBuffer::new(meta(), alloc::vec![0; 256]), udp::PacketBuffer::new(meta(), alloc::vec![0; 128]));
                self.port = if self.port == u16::MAX { 49_152 } else { self.port + 1 };
                if u.bind(self.port).is_err() {
                    return;
                }
                *sock = Some(self.sockets.add(u));
                sock.unwrap()
            }
        };
        let u = self.sockets.get_mut::<udp::Socket>(s);
        let from = IpEndpoint::new(IpAddress::Ipv4(gw), SERVER_PORT);
        let mut buf = [0u8; 128];
        while let Ok((n, meta)) = u.recv_slice(&mut buf) {
            if meta.endpoint == from {
                mapper.handle(now, &buf[..n]);
            }
        }
        let mut out = [0u8; 64];
        let n = mapper.poll(now, &mut out);
        if n > 0 {
            let _ = u.send_slice(&out[..n], from);
        }
        if let Some(news) = mapper.news() {
            println!("{news}");
        }
    }
}
