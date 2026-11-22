//! The board's HTTPS identity, for a deployment with an internet address:
//! a P-256 key made once and kept (`deployments/<id>/tls-key.p8`, private as
//! config.json is), and a self-signed certificate for the address, made
//! afresh with that key at every build. The clients pin the key, not the
//! certificate, so the pin outlives rebuilds and a change of address.
//!
//! The board gets the certificate (DER) and the bare 32-byte private
//! scalar: it parses no X.509 and no PKCS#8 (see ports/esp32/tls/front.c).

use std::net::Ipv4Addr;
use std::path::Path;

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};

const KEY_FILE: &str = "tls-key.p8";

pub struct Identity {
    /// The certificate, DER.
    pub cert: Vec<u8>,
    /// The private key as the board takes it.
    pub key: [u8; 32],
    /// What the clients pin: the key's SHA-256, base64, as curl's
    /// `--pinnedpubkey sha256//...` takes it.
    pub pin: String,
}

/// An internet address μCore can serve: a DNS name, or an IPv4 address.
/// Lower-cased, as SNI is compared.
pub fn check_host(host: &str) -> Result<String, String> {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.parse::<Ipv4Addr>().is_ok() {
        return Ok(host);
    }
    if host.contains(':') {
        return Err("μCore speaks IPv4 only: give a name, or an IPv4 address".into());
    }
    let label_ok = |l: &str| {
        !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if host.len() > 253 || !host.contains('.') || !host.split('.').all(label_ok) {
        return Err(format!("{host:?} is not an internet name (like ac.example.org) or an IPv4 address"));
    }
    Ok(host)
}

/// The deployment's identity for `host`; the key is made the first time.
pub fn ensure(dir: &Path, host: &str) -> Result<Identity, String> {
    let path = dir.join(KEY_FILE);
    let pkcs8 = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| format!("making the HTTPS key: {e}"))?;
            let der = key.serialize_der();
            crate::store::write_private(&path, &der)?;
            der
        }
    };
    let key = load(&pkcs8)?;
    let mut params = CertificateParams::new(vec![host.to_string()]).map_err(|e| format!("{host:?}: {e}"))?;
    params.distinguished_name.push(DnType::CommonName, host);
    let cert = params.self_signed(&key).map_err(|e| format!("the certificate: {e}"))?;
    Ok(Identity { cert: cert.der().to_vec(), key: scalar(&pkcs8)?, pin: pin_of(&key) })
}

/// The pin, if the deployment has a key yet.
pub fn pin(dir: &Path) -> Option<String> {
    let pkcs8 = std::fs::read(dir.join(KEY_FILE)).ok()?;
    load(&pkcs8).ok().map(|k| pin_of(&k))
}

fn load(pkcs8: &[u8]) -> Result<KeyPair, String> {
    KeyPair::from_pkcs8_der_and_sign_algo(&pkcs8.to_vec().into(), &PKCS_ECDSA_P256_SHA256).map_err(|e| format!("{KEY_FILE}: {e}"))
}

fn pin_of(key: &KeyPair) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(ucore::proto::crypto::sha256(&[&key.public_key_der()]))
}

/// One DER element at the start of `b`: its tag, its contents, and what
/// follows it.
fn element(b: &[u8]) -> Result<(u8, &[u8], &[u8]), String> {
    let bad = || "a malformed key".to_string();
    let (&tag, rest) = b.split_first().ok_or_else(bad)?;
    let (&first, rest) = rest.split_first().ok_or_else(bad)?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 2 || rest.len() < n {
            return Err(bad());
        }
        (rest[..n].iter().fold(0usize, |a, x| a << 8 | *x as usize), &rest[n..])
    };
    if rest.len() < len {
        return Err(bad());
    }
    Ok((tag, &rest[..len], &rest[len..]))
}

/// The private scalar in a PKCS#8 P-256 key: PrivateKeyInfo { version,
/// algorithm, OCTET STRING { ECPrivateKey { 1, OCTET STRING scalar, ... } } }.
fn scalar(pkcs8: &[u8]) -> Result<[u8; 32], String> {
    let bad = || "a malformed key".to_string();
    let (0x30, info, _) = element(pkcs8)? else { return Err(bad()) };
    let (0x02, _, rest) = element(info)? else { return Err(bad()) };
    let (0x30, _, rest) = element(rest)? else { return Err(bad()) };
    let (0x04, wrapped, _) = element(rest)? else { return Err(bad()) };
    let (0x30, ec, _) = element(wrapped)? else { return Err(bad()) };
    let (0x02, [1], rest) = element(ec)? else { return Err(bad()) };
    let (0x04, key, _) = element(rest)? else { return Err(bad()) };
    key.try_into().map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(check_host(" AC.Example.org. ").unwrap(), "ac.example.org");
        assert_eq!(check_host("203.0.113.7").unwrap(), "203.0.113.7");
        assert!(check_host("2001:db8::1").unwrap_err().contains("IPv4 only"));
        for bad in ["", "localhost", "-a.example.org", "a_b.example.org", "a..b", "https://ac.example.org"] {
            assert!(check_host(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_key_is_kept_and_the_pin_with_it() {
        let dir = std::env::temp_dir().join(format!("ucore-deploy-tls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(pin(&dir), None);
        let a = ensure(&dir, "ac.example.org").unwrap();
        let b = ensure(&dir, "other.example.org").unwrap();
        assert_eq!((a.key, &a.pin), (b.key, &b.pin), "the same key for a new address");
        assert_ne!(a.cert, b.cert);
        assert_eq!(pin(&dir).as_deref(), Some(a.pin.as_str()));
        assert_eq!(a.pin.len(), 44);
        // The scalar is the kept key's own (that the board signs with it is
        // what the QEMU test shows: its handshakes verify).
        let pkcs8 = std::fs::read(dir.join(KEY_FILE)).unwrap();
        assert!(pkcs8.windows(32).any(|w| w == a.key));
        assert!(a.cert.windows(14).any(|w| w == b"ac.example.org"));
        let ip = ensure(&dir, "203.0.113.7").unwrap();
        assert!(ip.cert.windows(4).any(|w| w == [203, 0, 113, 7]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scalars_come_out_of_pkcs8() {
        for _ in 0..8 {
            let k = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
            let der = k.serialize_der();
            let s = scalar(&der).unwrap();
            assert!(der.windows(32).any(|w| w == s));
        }
        assert!(scalar(b"\x30\x03\x02\x01\x00").is_err());
        assert!(scalar(b"").is_err());
    }
}
