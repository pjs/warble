// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The relay that a reachable member's Warble runs for its room, and how the others know it is really that one.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, RwLock};

use iroh::TransportAddr;
use iroh::address_lookup::AddrFilter;
use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRequest, RelayConfig, Server, ServerConfig, TlsConfig,
};
use iroh_relay::tls::CaTlsConfig;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Socket, Type};

use crate::gate::Gate;
use crate::{Result, failed};

/// A relay to use: its address, and the fingerprint of its certificate if no authority vouches for it.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct RelaySpec {
    pub url: String,
    pub cert: Option<[u8; 32]>,
}

/// The relays whose certificates no authority signed, each with its fingerprint. A fingerprint counts for its own host
/// and no other.
#[derive(Clone, Debug, Default)]
pub(crate) struct Pins(Arc<RwLock<HashSet<Pin>>>);

type Pin = (String, [u8; 32]);

/// The address of a relay, as people write it: `relay.example.org` is enough.
pub(crate) fn address(text: &str) -> Option<iroh::RelayUrl> {
    let text = text.trim();
    let full = if text.contains("://") { text.to_owned() } else { format!("https://{text}") };
    let u: iroh::RelayUrl = full.parse().ok()?;
    let host = u.host_str()?;
    let plain = |c: char| c.is_alphanumeric() || "-._[]:".contains(c);
    (matches!(u.scheme(), "https" | "http") && !host.is_empty() && host.chars().all(plain)).then_some(u)
}

/// Whether a text can be the address of a relay.
pub fn is_address(text: &str) -> bool {
    address(text).is_some()
}

fn host(url: &str) -> Option<String> {
    let u = address(url)?;
    Some(u.host_str()?.trim_matches(['[', ']']).to_owned())
}

impl Pins {
    pub fn add(&self, r: &RelaySpec) {
        if let (Some(c), Some(h)) = (r.cert, host(&r.url)) {
            self.0.write().expect("nobody panics here").insert((h, c));
        }
    }

    /// Lets through only relays that say nothing about where anyone is. The address of one that a member runs is that
    /// member's own, and has no place in a record that others than the members can read.
    pub fn nobodys(&self) -> AddrFilter {
        let pins = self.clone();
        AddrFilter::new(move |all| {
            let is_ok = |a: &&TransportAddr| matches!(a, TransportAddr::Relay(u) if pins.is_nobodys(u));
            Cow::Owned(all.iter().filter(is_ok).cloned().collect())
        })
    }

    pub fn is_nobodys(&self, relay: &iroh::RelayUrl) -> bool {
        let Some(h) = host(relay.as_str()) else { return false };
        let is_ip = h.parse::<std::net::IpAddr>().is_ok();
        !is_ip && !self.0.read().expect("nobody panics here").iter().any(|(p, _)| *p == h)
    }

    /// A relay as someone would name it, with its certificate if that is pinned.
    pub fn spec(&self, relay: &iroh::RelayUrl) -> RelaySpec {
        let h = host(relay.as_str());
        let cert =
            self.0.read().expect("nobody panics here").iter().find(|(p, _)| Some(p) == h.as_ref()).map(|(_, c)| *c);
        RelaySpec { url: relay.to_string(), cert }
    }

    /// Trusts what the usual authorities signed, and what is pinned.
    pub fn trust(&self) -> CaTlsConfig {
        let pins = self.clone();
        CaTlsConfig::custom_server_cert_verifier(Arc::new(move |provider: Arc<CryptoProvider>| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let usual = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(std::io::Error::other)?;
            Ok(Arc::new(Verifier { usual, pins: pins.clone() }) as Arc<dyn ServerCertVerifier>)
        }))
    }
}

#[derive(Debug)]
struct Verifier {
    usual: Arc<WebPkiServerVerifier>,
    pins: Pins,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        between: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let print = *blake3::hash(cert).as_bytes();
        if self.pins.0.read().expect("nobody panics here").contains(&(name.to_str().into_owned(), print)) {
            return Ok(ServerCertVerified::assertion());
        }
        self.usual.verify_server_cert(cert, between, name, ocsp, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.usual.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.usual.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.usual.supported_verify_schemes()
    }
}

/// Who may use the relay: the members of the rooms this device is in.
#[derive(Clone, Debug, Default)]
struct Guests(Arc<RwLock<HashSet<[u8; 32]>>>);

impl AccessControl for Guests {
    async fn on_connect(&self, r: &ClientRequest) -> Access {
        if self.0.read().expect("nobody panics here").contains(r.endpoint_id().as_bytes()) {
            Access::Allow
        } else {
            Access::Deny { reason: None }
        }
    }
}

/// Listens for IPv4 and IPv6 at once. Windows only does that when it is asked to.
fn both(port: u16) -> std::io::Result<TcpListener> {
    let s = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    s.set_only_v6(false)?;
    // On Windows this would let two programs have the same port. Elsewhere it frees the port right after the last one.
    #[cfg(unix)]
    s.set_reuse_address(true)?;
    s.bind(&SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 0], port)).into())?;
    s.listen(128)?;
    Ok(s.into())
}

/// A relay for the other members, on this device.
pub struct MemberRelay {
    guests: Guests,
    server: Server,
    gate: Option<Gate>,
    pub cert: [u8; 32],
    pub port: u16,
}

impl MemberRelay {
    /// Starts it on a port, or on any that is free if that one is taken.
    pub async fn start(port: u16) -> Result<Self> {
        Self::start_with(port, None).await
    }

    /// The same, for one that sends no more than `most` to others, in kbps, all of them together.
    pub async fn start_with(port: u16, most: Option<u32>) -> Result<Self> {
        let made = rcgen::generate_simple_self_signed(vec!["warble".into()]).map_err(failed)?;
        let cert = made.cert.der().clone();
        let print = *blake3::hash(&cert).as_bytes();
        let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).map_err(failed)?;
        let tls = rustls::ServerConfig::builder_with_provider(crate::provider())
            .with_safe_default_protocol_versions()
            .map_err(failed)?
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .map_err(failed)?;
        let any4 = |p: u16| TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], p)));
        let listener = both(port).or_else(|_| any4(port)).or_else(|_| both(0)).or_else(|_| any4(0))?;
        let port = listener.local_addr()?.port();
        let guests = Guests::default();
        // The plain one is only for checks that relays run, so nobody outside this PC can reach it.
        let mut relay = RelayConfig::new(([127, 0, 0, 1], 0));
        let cert = CertConfig::Manual { server_config: tls };
        let (listener, gate) = if let Some(most) = most {
            let inside = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
            let at = inside.local_addr()?;
            (inside, Some(Gate::open(listener, at, most)?))
        } else {
            (listener, None)
        };
        relay.tls = Some(TlsConfig::from_https_listener(listener, cert)?);
        relay.access = Arc::new(guests.clone());
        #[cfg(feature = "pretend")]
        if let Some(slow) = crate::pretend::slow() {
            relay.limits.client_rx = Some(iroh_relay::server::ClientRateLimit::new(slow));
            relay.access = Arc::new(iroh_relay::server::AllowAll);
        }
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        let server = Server::spawn(config).await.map_err(failed)?;
        Ok(Self { guests, server, gate, cert: print, port })
    }

    /// Says who may use it. Everyone else is turned away.
    pub fn allow(&self, who: impl IntoIterator<Item = [u8; 32]>) {
        *self.guests.0.write().expect("nobody panics here") = who.into_iter().collect();
    }

    /// Whether it was started with a limit. Only then it can get another one.
    pub fn is_limited(&self) -> bool {
        self.gate.is_some()
    }

    pub fn set_most(&self, kbps: u32) {
        self.gate.iter().for_each(|g| g.set_most(kbps));
    }

    /// How many bytes went out to others so far, if there is a limit.
    pub fn sent(&self) -> u64 {
        self.gate.as_ref().map_or(0, Gate::sent)
    }

    /// What to tell the others, for each address this device can be reached at.
    pub fn specs(&self, at: impl IntoIterator<Item = std::net::IpAddr>) -> Vec<RelaySpec> {
        let url = |ip| format!("https://{}/", SocketAddr::new(ip, self.port));
        at.into_iter().map(|ip| RelaySpec { url: url(ip), cert: Some(self.cert) }).collect()
    }

    /// How many bytes came in from everyone.
    #[cfg(feature = "pretend")]
    pub fn carried(&self) -> u64 {
        self.server.metrics().server.bytes_recv.get()
    }

    pub async fn stop(self) {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), self.server.shutdown()).await;
    }
}

pub(crate) fn is_public(u: &iroh::RelayUrl) -> bool {
    #[cfg(feature = "pretend")]
    if let Some(r) = crate::pretend::public() {
        return address(&r.url).as_ref() == Some(u);
    }
    static ALL: std::sync::LazyLock<HashSet<iroh::RelayUrl>> =
        std::sync::LazyLock::new(|| public().into_keys().collect());
    ALL.contains(u)
}

/// The public relays that n0 runs, by address.
pub(crate) fn public() -> HashMap<iroh::RelayUrl, Arc<iroh::RelayConfig>> {
    #[cfg(feature = "pretend")]
    if let Some(u) = crate::pretend::public().and_then(|r| address(&r.url)) {
        return HashMap::from([(u.clone(), Arc::new(iroh::RelayConfig::new(u, None)))]);
    }
    if crate::only_dht() {
        return HashMap::new();
    }
    let map = iroh::RelayMode::Default.relay_map();
    map.relays::<Vec<_>>().into_iter().map(|r| (r.url.clone(), r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_as_people_write_them() {
        for good in [
            "relay.example.org",
            " https://relay.example.org/ ",
            "relay.example.org:8443",
            "https://[2001:db8::1]:7843/",
        ] {
            let u = address(good).unwrap_or_else(|| panic!("{good}"));
            assert_eq!(u.scheme(), "https");
        }
        for bad in ["", "not an address!", "ftp://relay.example.org", "https://", "a b"] {
            assert!(!is_address(bad), "{bad}");
        }
    }

    #[test]
    fn a_public_record_names_no_relay_of_a_member() {
        let pins = Pins::default();
        pins.add(&RelaySpec { url: "https://home.example.net:7843".into(), cert: Some([1; 32]) });
        let relay = |u: &str| TransportAddr::Relay(address(u).unwrap());
        let all = vec![
            relay("https://relay.example.org"),
            relay("https://192.0.2.1:7843"),
            relay("https://[2001:db8::1]:7843"),
            relay("https://home.example.net:7843"),
            TransportAddr::Ip(([192, 0, 2, 1], 7843).into()),
        ];
        assert_eq!(*pins.nobodys().apply(&all), all[..1]);
    }
}
