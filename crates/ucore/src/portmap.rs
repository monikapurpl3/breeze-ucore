//! Asking the router to forward the HTTPS port from the internet: PCP
//! (RFC 6887), or NAT-PMP (RFC 6886) from a router that only speaks that.
//! IPv4, TCP, one port, the same number outside as inside.
//!
//! Sans-I/O, as the rest of the core: the port sends what [`Mapper::poll`]
//! gives to the gateway's UDP port [`SERVER_PORT`], hands what comes back
//! from there to [`Mapper::handle`], and logs what [`Mapper::news`] says.
//!
//! The port may already be taken on the router: forwarded by hand (to this
//! board, or elsewhere), or the router's own. Then the router refuses (PCP
//! with PREFER_FAILURE: CANNOT_PROVIDE_EXTERNAL) or offers another port
//! (NAT-PMP, or PCP without the option), which is given back at once, since
//! nobody outside would use it. Either way it is said once, μCore keeps
//! serving, and asks again later: a forward made by hand works without any
//! of this.

use core::fmt;
use core::net::Ipv4Addr;

/// The router's PCP and NAT-PMP port.
pub const SERVER_PORT: u16 = 5351;
/// The lifetime asked for; renewed well before it runs out.
const LIFETIME_S: u32 = 7200;
/// Renewed at least this often, so that a router which restarts and forgets
/// its forwards forwards again soon.
const RENEW_MS: u64 = 10 * 60_000;
/// Asked again this long after a refusal, a taken port or no answer.
const RETRY_MS: u64 = 10 * 60_000;
/// Sends of one question before it counts as unanswered: at 0, 250 ms,
/// 750 ms and 1.75 s (the RFCs' doubling, cut short: a router on the LAN
/// answers in milliseconds or not at all).
const TRIES: u8 = 4;
const FIRST_WAIT_MS: u64 = 250;
const TCP: u8 = 6;
/// PCP's result for "that external port, or none" (with PREFER_FAILURE).
const PCP_CANNOT_PROVIDE_EXTERNAL: u16 = 11;
const PCP_UNSUPP_OPTION: u16 = 5;
const PCP_MALFORMED_OPTION: u16 = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Proto {
    /// PCP, with PREFER_FAILURE until the router says it does not know it.
    Pcp { prefer: bool },
    NatPmp,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    Map,
    /// Give back the port the router offered instead.
    Release,
}

/// What there is to tell; said once each time it changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum News {
    /// Forwarded; with the router's own address, when it said (PCP does).
    Mapped { port: u16, public: Option<Ipv4Addr> },
    /// Taken on the router.
    Taken { port: u16 },
    /// The router said no: the protocol's result code.
    Refused { port: u16, pcp: bool, code: u16 },
    /// No answer to either protocol.
    Silent { port: u16 },
}

/// Not an address the internet can reach: private, shared (carrier-grade
/// NAT, 100.64/10) or link-local.
fn unreachable(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private() || ip.is_link_local() || ip.is_unspecified() || (o[0] == 100 && o[1] & 0xc0 == 64)
}

impl fmt::Display for News {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            News::Mapped { port, public: Some(ip) } if unreachable(ip) => write!(
                f,
                "port mapping: the router forwards port {port} here, but its own address, {ip}, is not on the internet \
                 (there is another router beyond it, perhaps your provider's): this board cannot be reached from outside"
            ),
            News::Mapped { port, public: Some(ip) } => write!(f, "port mapping: {ip}:{port} forwards here"),
            News::Mapped { port, public: None } => write!(f, "port mapping: the router forwards port {port} here"),
            News::Taken { port } => write!(
                f,
                "port mapping: port {port} is taken on the router. If you forwarded it to this board by hand, all is well; \
                 otherwise free it. Asking again every 10 minutes"
            ),
            News::Refused { port, pcp, code } => write!(
                f,
                "port mapping: the router refused ({} result {code}). Forward port {port} to this board by hand, \
                 or turn port mapping on in the router. Asking again every 10 minutes",
                if pcp { "PCP" } else { "NAT-PMP" }
            ),
            News::Silent { port } => write!(
                f,
                "port mapping: the router answers neither PCP nor NAT-PMP. Forward port {port} to this board by hand, \
                 or turn port mapping on in the router. Asking again every 10 minutes"
            ),
        }
    }
}

pub struct Mapper {
    port: u16,
    /// PCP's mapping nonce: the same for this mapping's renewals and release.
    nonce: [u8; 12],
    /// This board's address and its gateway's.
    net: Option<(Ipv4Addr, Ipv4Addr)>,
    proto: Proto,
    /// The question being asked and how many times it was sent; none while
    /// waiting for a renewal or a retry.
    ask: Option<(Ask, u8)>,
    /// When to send next: a resend, a renewal or a retry.
    at: u64,
    news: Option<News>,
    said: Option<News>,
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

impl Mapper {
    pub fn new(port: u16, nonce: [u8; 12]) -> Self {
        Self { port, nonce, net: None, proto: Proto::Pcp { prefer: true }, ask: None, at: 0, news: None, said: None }
    }

    /// The network came up, changed or went: this board's address and the
    /// gateway's. Asks at once on a new one.
    pub fn network(&mut self, net: Option<(Ipv4Addr, Ipv4Addr)>, now: u64) {
        if net != self.net {
            self.net = net;
            self.proto = Proto::Pcp { prefer: true };
            self.ask = None;
            self.at = now;
            self.said = None;
        }
    }

    /// Where to send, and to take answers only from.
    pub fn gateway(&self) -> Option<Ipv4Addr> {
        self.net.map(|n| n.1)
    }

    /// What to log, once.
    pub fn news(&mut self) -> Option<News> {
        self.news.take()
    }

    fn tell(&mut self, n: News) {
        if self.said != Some(n) {
            self.said = Some(n);
            self.news = Some(n);
        }
    }

    /// The datagram due now for the gateway, written into `out`: its length,
    /// or 0 if nothing is due.
    pub fn poll(&mut self, now: u64, out: &mut [u8; 64]) -> usize {
        let Some((me, _)) = self.net else { return 0 };
        if now < self.at {
            return 0;
        }
        let (ask, sent) = self.ask.unwrap_or((Ask::Map, 0));
        if sent == TRIES {
            self.ask = None;
            self.at = now + RETRY_MS;
            match (self.proto, ask) {
                // Some routers only speak NAT-PMP and drop what they do not know.
                (Proto::Pcp { .. }, Ask::Map) => {
                    self.proto = Proto::NatPmp;
                    self.ask = Some((Ask::Map, 0));
                    self.at = now;
                    return self.poll(now, out);
                }
                (Proto::NatPmp, Ask::Map) => {
                    self.proto = Proto::Pcp { prefer: true };
                    self.tell(News::Silent { port: self.port });
                }
                // A release nobody confirmed: the offer lapses by itself.
                (_, Ask::Release) => {}
            }
            return 0;
        }
        self.ask = Some((ask, sent + 1));
        self.at = now + (FIRST_WAIT_MS << sent);
        self.write(ask, me, out)
    }

    fn write(&self, ask: Ask, me: Ipv4Addr, out: &mut [u8; 64]) -> usize {
        *out = [0; 64];
        // A release asks for nothing, for no time.
        let (life, suggest) = if ask == Ask::Map { (LIFETIME_S, self.port) } else { (0, 0) };
        match self.proto {
            Proto::NatPmp => {
                out[1] = 2; // map TCP
                out[4..6].copy_from_slice(&self.port.to_be_bytes());
                out[6..8].copy_from_slice(&suggest.to_be_bytes());
                out[8..12].copy_from_slice(&life.to_be_bytes());
                12
            }
            Proto::Pcp { prefer } => {
                out[0] = 2; // version
                out[1] = 1; // MAP request
                out[4..8].copy_from_slice(&life.to_be_bytes());
                // This board's address, IPv4-mapped.
                out[18..20].copy_from_slice(&[0xff, 0xff]);
                out[20..24].copy_from_slice(&me.octets());
                out[24..36].copy_from_slice(&self.nonce);
                out[36] = TCP;
                out[40..42].copy_from_slice(&self.port.to_be_bytes());
                out[42..44].copy_from_slice(&suggest.to_be_bytes());
                // Any outside address (::ffff:0.0.0.0).
                out[54..56].copy_from_slice(&[0xff, 0xff]);
                if prefer && ask == Ask::Map {
                    out[60] = 2; // PREFER_FAILURE, no data
                    64
                } else {
                    60
                }
            }
        }
    }

    /// A datagram from the gateway's port [`SERVER_PORT`].
    pub fn handle(&mut self, now: u64, b: &[u8]) {
        let Some((ask, _)) = self.ask else { return };
        if b.len() < 4 || b[1] & 0x80 == 0 {
            return;
        }
        match (b[0], self.proto) {
            // A NAT-PMP router's "unsupported version" to PCP: speak NAT-PMP.
            (0, Proto::Pcp { .. }) => {
                self.proto = Proto::NatPmp;
                self.ask = Some((ask, 0));
                self.at = now;
            }
            (0, Proto::NatPmp) if b[1] == 130 && b.len() >= 16 && be16(&b[8..]) == self.port => {
                self.answered(now, ask, be16(&b[2..]), be16(&b[10..]), be32(&b[12..]), None);
            }
            (2, Proto::Pcp { prefer }) if b[1] == 0x81 => {
                let code = u16::from(b[3]);
                let map = b.len() >= 60 && b[24..36] == self.nonce;
                if code == 0 && !map {
                    return;
                }
                if prefer && (code == PCP_UNSUPP_OPTION || code == PCP_MALFORMED_OPTION) {
                    self.proto = Proto::Pcp { prefer: false };
                    self.ask = Some((ask, 0));
                    self.at = now;
                    return;
                }
                let (external, public) = if map {
                    let v4 = b[44..54].iter().all(|x| *x == 0) && b[54..56] == [0xff, 0xff];
                    (be16(&b[42..]), v4.then(|| Ipv4Addr::new(b[56], b[57], b[58], b[59])))
                } else {
                    (0, None)
                };
                self.answered(now, ask, code, external, be32(&b[4..]), public);
            }
            _ => {}
        }
    }

    fn answered(&mut self, now: u64, ask: Ask, code: u16, external: u16, life: u32, public: Option<Ipv4Addr>) {
        let pcp = self.proto != Proto::NatPmp;
        self.ask = None;
        self.at = now + RETRY_MS;
        if ask == Ask::Release {
            return;
        }
        if pcp && code == PCP_CANNOT_PROVIDE_EXTERNAL {
            self.tell(News::Taken { port: self.port });
        } else if code != 0 || life == 0 {
            self.tell(News::Refused { port: self.port, pcp, code });
        } else if external != self.port {
            self.tell(News::Taken { port: self.port });
            self.ask = Some((Ask::Release, 0));
            self.at = now;
        } else {
            // Half the lifetime the router gave, within reason.
            self.at = now + (u64::from(life) * 500).clamp(30_000, RENEW_MS);
            self.tell(News::Mapped { port: external, public });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 50);
    const GW: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);
    const NONCE: [u8; 12] = [7; 12];

    fn up() -> Mapper {
        let mut m = Mapper::new(443, NONCE);
        m.network(Some((ME, GW)), 0);
        m
    }

    fn send(m: &mut Mapper, now: u64) -> Vec<u8> {
        let mut out = [0u8; 64];
        let n = m.poll(now, &mut out);
        out[..n].to_vec()
    }

    /// A PCP router's answer to `req`, as RFC 6887 lays it out.
    fn pcp_answer(req: &[u8], code: u8, life: u32, port: u16, public: [u8; 4]) -> Vec<u8> {
        let mut b = vec![0u8; 60];
        b[0] = 2;
        b[1] = 0x81;
        b[3] = code;
        b[4..8].copy_from_slice(&life.to_be_bytes());
        b[24..42].copy_from_slice(&req[24..42]);
        b[42..44].copy_from_slice(&port.to_be_bytes());
        b[54..56].copy_from_slice(&[0xff, 0xff]);
        b[56..60].copy_from_slice(&public);
        b
    }

    fn natpmp_answer(code: u16, internal: u16, external: u16, life: u32) -> Vec<u8> {
        let mut b = vec![0u8; 16];
        b[1] = 130;
        b[2..4].copy_from_slice(&code.to_be_bytes());
        b[8..10].copy_from_slice(&internal.to_be_bytes());
        b[10..12].copy_from_slice(&external.to_be_bytes());
        b[12..16].copy_from_slice(&life.to_be_bytes());
        b
    }

    #[test]
    fn pcp_maps_with_prefer_failure_and_renews() {
        let mut m = up();
        let req = send(&mut m, 0);
        assert_eq!(req.len(), 64);
        assert_eq!((req[0], req[1], be32(&req[4..]), &req[20..24], &req[24..36]), (2, 1, 7200, &ME.octets()[..], &NONCE[..]));
        assert_eq!((req[36], be16(&req[40..]), be16(&req[42..]), req[60]), (6, 443, 443, 2));
        assert!(send(&mut m, 100).is_empty());
        m.handle(120, &pcp_answer(&req, 0, 7200, 443, [203, 0, 113, 9]));
        let news = m.news().unwrap();
        assert_eq!(news, News::Mapped { port: 443, public: Some(Ipv4Addr::new(203, 0, 113, 9)) });
        assert_eq!(news.to_string(), "port mapping: 203.0.113.9:443 forwards here");
        assert!(send(&mut m, 120 + RENEW_MS - 1).is_empty());
        let again = send(&mut m, 120 + RENEW_MS);
        assert_eq!(&again[24..36], &NONCE[..], "a renewal keeps the nonce");
        m.handle(120 + RENEW_MS + 5, &pcp_answer(&again, 0, 7200, 443, [203, 0, 113, 9]));
        assert_eq!(m.news(), None, "a renewal is not news");
    }

    #[test]
    fn a_port_already_taken_is_said_once_and_asked_again_later() {
        let mut m = up();
        let req = send(&mut m, 0);
        m.handle(10, &pcp_answer(&req, 11, 0, 0, [0; 4]));
        let news = m.news().unwrap();
        assert_eq!(news, News::Taken { port: 443 });
        assert!(news.to_string().contains("by hand, all is well"));
        assert!(send(&mut m, 10 + RETRY_MS - 1).is_empty());
        let req = send(&mut m, 10 + RETRY_MS);
        assert_eq!(req.len(), 64);
        m.handle(10 + RETRY_MS + 1, &pcp_answer(&req, 11, 0, 0, [0; 4]));
        assert_eq!(m.news(), None);
    }

    #[test]
    fn another_port_offered_is_given_back() {
        // PCP without PREFER_FAILURE (the router did not know it).
        let mut m = up();
        let req = send(&mut m, 0);
        let mut bad = pcp_answer(&req, 5, 0, 0, [0; 4]);
        bad.truncate(24);
        m.handle(5, &bad);
        let req = send(&mut m, 5);
        assert_eq!(req.len(), 60, "asked again, without the option");
        m.handle(6, &pcp_answer(&req, 0, 7200, 1024, [203, 0, 113, 9]));
        assert_eq!(m.news(), Some(News::Taken { port: 443 }));
        let release = send(&mut m, 6);
        assert_eq!((release.len(), be32(&release[4..]), &release[24..36]), (60, 0, &NONCE[..]));
        m.handle(7, &pcp_answer(&release, 0, 0, 1024, [0; 4]));
        assert!(send(&mut m, 8).is_empty());
        assert_eq!(send(&mut m, 7 + RETRY_MS).len(), 60);
    }

    #[test]
    fn a_natpmp_router_is_spoken_to_in_natpmp() {
        let mut m = up();
        send(&mut m, 0);
        // NAT-PMP's "unsupported version" to the PCP request.
        m.handle(3, &[0, 129, 0, 1, 0, 0, 0, 9]);
        let req = send(&mut m, 3);
        assert_eq!(req, [0, 2, 0, 0, 1, 187, 1, 187, 0, 0, 28, 32]);
        // Taken: the router offers another port, which goes back at once.
        m.handle(4, &natpmp_answer(0, 443, 60000, 7200));
        assert_eq!(m.news(), Some(News::Taken { port: 443 }));
        assert_eq!(send(&mut m, 4), [0, 2, 0, 0, 1, 187, 0, 0, 0, 0, 0, 0]);
        m.handle(5, &natpmp_answer(0, 443, 0, 0));
        // Free later: mapped, and renewed in NAT-PMP.
        let req = send(&mut m, 5 + RETRY_MS);
        assert_eq!(req.len(), 12);
        m.handle(5 + RETRY_MS, &natpmp_answer(0, 443, 443, 3600));
        assert_eq!(m.news(), Some(News::Mapped { port: 443, public: None }));
        assert_eq!(send(&mut m, 5 + RETRY_MS + RENEW_MS).len(), 12);
        // An answer about another internal port is someone else's.
        m.handle(6 + RETRY_MS + RENEW_MS, &natpmp_answer(2, 80, 0, 0));
        assert_eq!(m.news(), None);
    }

    #[test]
    fn a_silent_router_gets_pcp_then_natpmp_then_a_rest() {
        let mut m = up();
        let mut sent = vec![];
        for t in (0..7500).step_by(50) {
            let d = send(&mut m, t);
            if !d.is_empty() {
                sent.push((t, d.len()));
            }
        }
        assert_eq!(sent, [(0, 64), (250, 64), (750, 64), (1750, 64), (3750, 12), (4000, 12), (4500, 12), (5500, 12)]);
        assert_eq!(m.news(), None);
        assert!(send(&mut m, 7500).is_empty());
        assert_eq!(m.news(), Some(News::Silent { port: 443 }));
        assert_eq!(send(&mut m, 7500 + RETRY_MS).len(), 64, "PCP again at the retry");
    }

    #[test]
    fn refusals_and_a_new_network() {
        let mut m = up();
        send(&mut m, 0);
        m.handle(1, &[0, 129, 0, 1]);
        send(&mut m, 1);
        m.handle(2, &natpmp_answer(2, 443, 0, 0));
        let news = m.news().unwrap();
        assert_eq!(news, News::Refused { port: 443, pcp: false, code: 2 });
        assert!(news.to_string().starts_with("port mapping: the router refused (NAT-PMP result 2)"));
        // A new address: asked at once, in PCP, and said again.
        m.network(Some((Ipv4Addr::new(192, 168, 1, 51), GW)), 100);
        let req = send(&mut m, 100);
        assert_eq!((req.len(), &req[20..24]), (64, &[192, 168, 1, 51][..]));
        m.handle(101, &pcp_answer(&req, 2, 0, 0, [0; 4]));
        assert_eq!(m.news(), Some(News::Refused { port: 443, pcp: true, code: 2 }));
        m.network(None, 200);
        assert!(send(&mut m, 300).is_empty());
    }

    #[test]
    fn behind_another_nat_is_said() {
        let mut m = up();
        let req = send(&mut m, 0);
        m.handle(1, &pcp_answer(&req, 0, 7200, 443, [100, 72, 3, 4]));
        assert!(m.news().unwrap().to_string().contains("100.72.3.4, is not on the internet"));
        // Stray answers: wrong nonce, nothing asked.
        let mut other = pcp_answer(&req, 0, 7200, 443, [1, 2, 3, 4]);
        other[24] ^= 1;
        let mut m = up();
        let req = send(&mut m, 0);
        m.handle(1, &other);
        assert_eq!(m.news(), None);
        m.handle(2, &pcp_answer(&req, 0, 7200, 443, [1, 2, 3, 4]));
        m.handle(3, &pcp_answer(&req, 0, 7200, 443, [9, 9, 9, 9]));
        assert_eq!(m.news(), Some(News::Mapped { port: 443, public: Some(Ipv4Addr::new(1, 2, 3, 4)) }));
    }
}
