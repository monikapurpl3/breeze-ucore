//! What the deployer gives a μCore, apart from its firmware: `config.json`
//! (the API key and the units, Breeze Core's own format), `env.json`
//! (μCore's environment: Wi-Fi, zone, time server, name, internet name) and,
//! for a board reachable from the internet, its certificate and key, in a
//! small flash partition of their own (`ucorecfg`).
//!
//! μCore only reads it. The deployer writes it whole over USB, so a new unit
//! or Wi-Fi password needs no new firmware, and the store (paired devices,
//! programs, timers) is never touched by it. The partition is a
//! [`FlashLog`](crate::flashlog::FlashLog) like the store, built on the
//! deployer's machine with [`image`].

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::flashlog::{Flash, FlashLog};

pub const CONFIG: &str = "config.json";
pub const ENV: &str = "env.json";
/// The HTTPS front's certificate (DER, ECDSA P-256, made by the deployer and
/// pinned by the clients) and its key (the raw 32-byte private scalar).
pub const TLS_CERT: &str = "tls.der";
pub const TLS_KEY: &str = "tls.key";

/// μCore's environment, which Breeze Core takes from the machine it runs on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Env {
    /// The Wi-Fi network; empty on a wired or emulated board.
    #[serde(default)]
    pub wifi_ssid: String,
    #[serde(default)]
    pub wifi_password: String,
    /// The zone as a POSIX TZ rule (see [`crate::tz`]).
    #[serde(default = "default_tz")]
    pub tz: String,
    /// The time server: a name or an address.
    #[serde(default = "default_ntp")]
    pub ntp: String,
    /// The name the board gives the network.
    #[serde(default = "default_hostname")]
    pub hostname: String,
    /// The name the board is reached by from the internet (or its address):
    /// the only one its HTTPS front answers to. Empty: no HTTPS.
    #[cfg(feature = "https")]
    #[serde(default)]
    pub public_host: String,
    /// Ask the router, by PCP or NAT-PMP, to forward the HTTPS port.
    #[cfg(feature = "https")]
    #[serde(default = "yes")]
    pub map_port: bool,
}

#[cfg(feature = "https")]
fn yes() -> bool {
    true
}

fn default_tz() -> String {
    "UTC0".into()
}

fn default_ntp() -> String {
    "pool.ntp.org".into()
}

fn default_hostname() -> String {
    "breeze-ucore".into()
}

impl Default for Env {
    fn default() -> Self {
        Self {
            wifi_ssid: String::new(),
            wifi_password: String::new(),
            tz: default_tz(),
            ntp: default_ntp(),
            hostname: default_hostname(),
            #[cfg(feature = "https")]
            public_host: String::new(),
            #[cfg(feature = "https")]
            map_port: true,
        }
    }
}

/// Flash that is only RAM: for building an image, and for a board (or an
/// emulator) whose flash cannot be used.
pub struct RamFlash(pub Vec<u8>);

impl RamFlash {
    /// Erased flash of that size.
    pub fn new(size: usize) -> Self {
        Self(alloc::vec![0xFF; size])
    }
}

impl Flash for RamFlash {
    fn size(&self) -> u32 {
        self.0.len() as u32
    }

    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), String> {
        let at = offset as usize;
        let src = self.0.get(at..at + buf.len()).ok_or("read past the end")?;
        buf.copy_from_slice(src);
        Ok(())
    }

    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), String> {
        let at = offset as usize;
        let dst = self.0.get_mut(at..at + data.len()).ok_or("write past the end")?;
        // As NOR flash: a write only clears bits.
        for (m, b) in dst.iter_mut().zip(data) {
            *m &= *b;
        }
        Ok(())
    }

    fn erase(&mut self, offset: u32, len: u32) -> Result<(), String> {
        let at = offset as usize;
        self.0.get_mut(at..at + len as usize).ok_or("erase past the end")?.fill(0xFF);
        Ok(())
    }
}

/// The partition's bytes, holding exactly these files: what the deployer
/// writes to `ucorecfg`.
pub fn image(size: usize, files: &[(&str, &[u8])]) -> Result<Vec<u8>, String> {
    let mut log = FlashLog::open(RamFlash::new(size))?;
    for (name, bytes) in files {
        log.begin(name, true)?;
        let wrote = log.write(bytes);
        let ended = log.end(wrote.is_ok());
        wrote.and(ended)?;
    }
    Ok(log.into_flash().0)
}

/// Read the environment, or the defaults if there is none or it does not
/// parse (said through `log`).
pub fn env<F: Flash>(log: &mut FlashLog<F>, warn: &mut dyn FnMut(&str)) -> Env {
    match log.read(ENV) {
        Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            warn(&alloc::format!("{ENV}: {e}; using the defaults"));
            Env::default()
        }),
        Ok(None) => Env::default(),
        Err(e) => {
            warn(&alloc::format!("{ENV}: {e}; using the defaults"));
            Env::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_opens_with_its_files() {
        let config = br#"{"api_key": "k", "units": []}"#;
        let env = br#"{"wifi_ssid": "home", "wifi_password": "secret", "tz": "CET-1CEST,M3.5.0,M10.5.0/3"}"#;
        let bytes = image(32 * 1024, &[(CONFIG, config), (ENV, env)]).unwrap();
        assert_eq!(bytes.len(), 32 * 1024);
        let mut log = FlashLog::open(RamFlash(bytes)).unwrap();
        assert_eq!(log.read(CONFIG).unwrap().unwrap(), config);
        let e = super::env(&mut log, &mut |_| panic!("no warning"));
        assert_eq!((e.wifi_ssid.as_str(), e.tz.as_str(), e.ntp.as_str()), ("home", "CET-1CEST,M3.5.0,M10.5.0/3", "pool.ntp.org"));
        #[cfg(feature = "https")]
        assert_eq!((e.public_host.as_str(), e.map_port), ("", true));
    }

    #[test]
    fn a_build_without_https_reads_an_environment_with_it() {
        // The deployer writes the internet fields always; a firmware built
        // without them must read the rest as it is.
        let env = br#"{"tz": "UTC0", "hostname": "x", "public_host": "ac.example.org", "map_port": false}"#;
        let bytes = image(16 * 1024, &[(ENV, env)]).unwrap();
        let e = super::env(&mut FlashLog::open(RamFlash(bytes)).unwrap(), &mut |w| panic!("{w}"));
        assert_eq!(e.hostname, "x");
        #[cfg(feature = "https")]
        assert_eq!((e.public_host.as_str(), e.map_port), ("ac.example.org", false));
    }

    #[test]
    fn no_environment_is_the_defaults() {
        let mut log = FlashLog::open(RamFlash::new(16 * 1024)).unwrap();
        assert_eq!(env(&mut log, &mut |_| panic!("no warning")), Env::default());
        let bytes = image(16 * 1024, &[(ENV, b"not json")]).unwrap();
        let mut warned = false;
        assert_eq!(env(&mut FlashLog::open(RamFlash(bytes)).unwrap(), &mut |_| warned = true), Env::default());
        assert!(warned);
    }
}
